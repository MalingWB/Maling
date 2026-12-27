import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import { displayAppError } from '@/i18n';
import { useComposerResize } from '@/hooks/use-composer-resize';
import { ComposerResizeHandle } from '@/components/conversation/ComposerResizeHandle';
import { Send, Paperclip, Workflow, Route, Bot, Folders, Plus, ChevronDown, Settings2, AlarmClock, X, Laptop, GitFork, Check, Loader2 } from 'lucide-react';
import type { AgentRegistryVm, ConversationAutoConfigVm, ConversationCreateInput, ConversationDirectConfigVm, ConversationRunModeVm, ConversationWorkLocation, ConversationWorkspaceVm, ProfileVm, RunModeManagementTab, WorkflowRepairTarget, WorkflowTemplateStore } from '../../types';
import { Button } from '@/components/ui/button';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { canOpenRunModeManagement, CONVERSATION_RUN_MODE_ORDER, directConfigForAgent, includeOptionalEntryForSubmit, normalizeConversationAutoConfigForSubmit, normalizeConversationDirectConfigForSubmit, optionalRunModeText, resolveDirectDraftConfig, setOptionalEntryPreference, shouldShowOptionalEntryToggle } from '@/lib/conversation-run-mode-config';
import { groupSelectableAgentOptions, normalizeConfigOptionOverrides, selectableAgentOptions, type SelectableAgentOption, validateAutoConfig, validateDirectConfig, validateWorkflowTemplateForConversationStartWithFreshProfiles, workflowRepairTargetForTemplate } from '@/lib/run-mode-validation';
import { useAttachmentPicker, useWindowDragGuard } from '@/lib/attachment-service';
import { ComposerContextArea } from '@/components/shared/ComposerContextArea';
import { ComposerRoleChip } from './ComposerRoleChip';
import { unavailableSkill } from '@/lib/inline-skill';
import { useComposerConnectionContext } from './ComposerConnectionContext';
import type { ComposerConnectionBinding } from './ComposerConnectionMenu';
import { useConversationComposerDraft, type ConversationComposerRemoteBinding } from '@/lib/conversation-composer-draft';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { shouldBackspaceClearRemoteBinding } from '@/lib/conversation-composer-remote-chip';
import { AgentIcon, AgentIdentityLabel } from '@/components/AgentIdentityLabel';
import { ComposerAddMenu, type OpenComposerManagement } from './ComposerAddMenu';
import { useAgentCommands } from '@/hooks/useAgentCommands';
import { useProbeSelectedAgent } from '@/hooks/useAgentHealth';
import { useSlashCommandController } from '@/hooks/useSlashCommandController';
import { useMentionMenuLabels } from '@/hooks/useMentionWorkspaceFiles';
import { SlashCommandMenu } from '@/components/conversation/SlashCommandMenu';
import { ComposerLeadingAdornment } from '@/components/conversation/ComposerLeadingAdornment';
import {
  AcpModelThoughtSelects,
  rememberAcpModelBoundOverrides,
  switchAcpModelBoundOverrides,
  updateAcpConfigOptionOverride,
} from '@/components/acp/AcpModelThoughtSelects';
import { AcpSingleConfigMenu } from '@/components/acp/AcpSingleConfigMenu';
import {
  buildSlashCatalog,
  catalogRoleSnapshot,
  composerShortcutKey,
  leadingNativeCommand,
  slashSendableText,
} from '@/lib/slash-command';
import { useLeadingAdornmentTextIndent } from '@/hooks/useLeadingAdornmentTextIndent';
import { ScheduledTaskDialog } from '@/components/conversation/ScheduledTaskDialog';
import type { ScheduledScheduleInput } from '@/types';
import { validateScheduledConversationInput } from '@/lib/scheduled-task-validation';
import { formatScheduledScheduleInput } from '@/lib/scheduled-task-formatting';
import { PromptInput, PromptInputTextarea } from '@/components/prompt-kit/prompt-input';
import { CONVERSATION_HOME_COMPOSER_LAYOUT } from '@/lib/conversation-composer-layout';
import { workflowTemplateDisplayName } from '@/lib/workflow-template';
import { useOverflowTooltip } from '@/hooks/useOverflowTooltip';
import { useWebviewMeasuredContainer } from '@/hooks/use-webview-measured-container';
import { cn } from '@/lib/utils';
import {
  addComposerQuote,
  addComposerWorkspaceFile,
  hasUserPromptPayload,
  type ComposerQuoteDraft,
  type ComposerWorkspaceFileRef,
} from '@/lib/composer-context';
import { composerQuoteFailureMessage } from '@/lib/composer-quote-i18n';
import { onTerminalQuote } from '@/lib/terminal-quote-bus';
import { GitBranchSelector } from '@/components/git/GitBranchSelector';
import {
  createDraftAttachmentWorkspaceResource,
  draftAttachmentWorkspaceResourceKey,
  scheduledTaskConfigWorkspaceResourceKey,
  useOptionalRightWorkspace,
  type RightWorkspaceResource,
} from '@/components/workspace/right-workspace-context';
import { composerWorkspaceFileRefFromEntry, openWorkspaceFileReference } from '@/lib/workspace-file-reference';
import { workspaceRootRef } from '@/lib/workspace-root';
import { type AddWorkspaceFileRefResult, useWorkspaceFileReferenceBridge } from '@/components/workspace/workspace-file-reference-bridge';

interface ConversationComposerProps {
  projectId: string;
  workspaceName: string;
  workspaces: ConversationWorkspaceVm[];
  runMode: ConversationRunModeVm;
  runModeRead?: 'loading' | 'error';
  onRetryRunMode?: () => void;
  agentRegistry: AgentRegistryVm | null;
  workflowTemplates: WorkflowTemplateStore | null;
  profiles: ProfileVm[];
  busy: boolean;
  inlineContentMaxBytes: number;
  initialScheduledMode?: boolean;
  scheduledTaskCreated?: boolean;
  workLocation: ConversationWorkLocation;
  onRunModeChange: (mode: ConversationRunModeVm, projectId: string) => void;
  onLoadProfiles: () => Promise<ProfileVm[]>;
  onSubmit: (input: ConversationCreateInput, remote?: ConversationComposerRemoteBinding | null, sentAttachments?: readonly { id: string; name: string }[]) => Promise<string | null | undefined> | string | null | undefined;
  onCreateScheduledTask?: (input: ConversationCreateInput & { schedule: ScheduledScheduleInput; overlapPolicy: 'skip_when_running' | 'retry_when_busy'; sessionPolicy?: 'new' | 'continuous' }) => Promise<void>;
  onScheduledTaskCreated?: () => void;
  onOpenAgentManagement: () => void;
  onOpenComposerManagement?: OpenComposerManagement;
  onOpenScheduledTasks: () => void;
  onOpenRunModeSettings: (tab: RunModeManagementTab) => void;
  onWorkflowRepairTargetChange?: (target: WorkflowRepairTarget | null) => void;
  onWorkspaceChange: (projectId: string) => void;
  onWorkLocationChange: (location: ConversationWorkLocation, projectId: string) => Promise<void> | void;
  onScheduledModeExit?: () => void;
  /** Home-composer connection attach (pre-first-turn). Draft state lives in the
   *  parent; the run binding happens after creation. Omit to hide the entry. */
  connectionAttach?: Extract<ComposerConnectionBinding, { kind: 'draft' }>;
}

interface ConversationWorkspaceControlProps {
  projectId: string;
  workspaceName: string;
  workspaces: ConversationWorkspaceVm[];
  onWorkspaceChange: (projectId: string) => void;
  variant?: 'toolbar' | 'info';
  // remote decision d: while a remote task binding is active, render the selector even with a
  // single local workspace so the local landing workspace stays an explicit choice.
  forceSelector?: boolean;
}

const CONTEXT_CONTROL_INTERACTION_CLASS_NAME = 'bg-transparent text-foreground transition-colors hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent focus-visible:text-accent-foreground data-[state=open]:bg-accent data-[state=open]:text-accent-foreground dark:bg-transparent dark:hover:bg-accent/50 dark:focus-visible:bg-accent/50 dark:data-[state=open]:bg-accent/50';
const CONVERSATION_WORKSPACE_INFO_CURVE_VIEW_BOX = '0 0 48 28';
const CONVERSATION_WORKSPACE_INFO_CURVE_PATH = 'M0 28L20.14 4Q23.497 0 29.497 0H48V28Z';

export function ScheduledTaskCreatedNotice({ onOpenScheduledTasks }: { onOpenScheduledTasks: () => void }) {
  return (
    <div className="px-3 text-xs text-muted-foreground" role="status">
      <Trans i18nKey="scheduled.composer.created" components={{
        tasks: (
          <a
            href="/chat/scheduled-tasks"
            className="rounded-sm font-medium text-link underline-offset-4 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2"
            onClick={(event) => {
              if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
              event.preventDefault();
              onOpenScheduledTasks();
            }}
          />
        ),
      }} />
    </div>
  );
}
export function ConversationWorkspaceControl({
  projectId,
  workspaceName,
  workspaces,
  onWorkspaceChange,
  variant = 'toolbar',
  forceSelector = false,
}: ConversationWorkspaceControlProps) {
  const { t } = useTranslation();
  const selectedWorkspaceName = workspaces.find((workspace) => workspace.projectId === projectId)?.name ?? workspaceName;
  const selectTriggerRef = useRef<HTMLButtonElement>(null);
  const selectionUsedPointerRef = useRef(false);
  const [selectOpen, setSelectOpen] = useState(false);
  const {
    valueRef,
    tooltipOpen,
    handleTooltipFocus,
    hideTooltip,
    handleTooltipOpenChange,
  } = useOverflowTooltip<HTMLSpanElement>({ always: variant === 'info' });
  const controlClassName = variant === 'info'
    ? `${CONVERSATION_HOME_COMPOSER_LAYOUT.workspaceControlClassName} flex h-7 w-7 flex-none items-center justify-center gap-1.5 rounded-md border border-transparent px-0 text-sm shadow-none data-[size=default]:h-7 [&>svg:last-child]:hidden @xs/conversation-context:w-fit @xs/conversation-context:max-w-full @xs/conversation-context:flex-initial @xs/conversation-context:justify-between @xs/conversation-context:px-1.5 @xs/conversation-context:[&>svg:last-child]:block`
    : `${CONVERSATION_HOME_COMPOSER_LAYOUT.workspaceControlClassName} flex h-9 items-center gap-2 rounded-full border border-border/50 bg-gold-surface-high/35 px-3 text-sm text-foreground shadow-none`;
  const triggerSurfaceClassName = variant === 'info'
    ? CONTEXT_CONTROL_INTERACTION_CLASS_NAME
    : 'hover:bg-gold-surface-high/55 dark:bg-gold-surface-high/35 dark:hover:bg-gold-surface-high/55';
  const triggerEvents = {
    onPointerLeave: hideTooltip,
    onPointerDown: () => {
      selectionUsedPointerRef.current = true;
      hideTooltip();
    },
    onKeyDown: () => {
      selectionUsedPointerRef.current = false;
    },
    onFocus: handleTooltipFocus,
    onBlur: hideTooltip,
  };
  const value = (
    <span className={cn('flex min-w-0 flex-1 items-center', variant === 'info' ? 'gap-1.5' : 'gap-2')}>
      <Folders className={cn('size-3.5 shrink-0', variant === 'info' ? 'text-current' : 'text-muted-foreground/80')} />
      <span
        ref={valueRef}
        data-conversation-workspace-value="true"
        className={cn('min-w-0 truncate', variant === 'info' && 'hidden @xs/conversation-context:inline')}
      >
        {selectedWorkspaceName}
      </span>
    </span>
  );

  return (
    <TooltipProvider>
      <Tooltip open={tooltipOpen && !selectOpen} onOpenChange={handleTooltipOpenChange}>
        {workspaces.length > 1 || forceSelector ? (
          <Select
            value={projectId}
            onValueChange={onWorkspaceChange}
            onOpenChange={(open) => {
              setSelectOpen(open);
              hideTooltip();
            }}
          >
            <TooltipTrigger asChild>
              <SelectTrigger
                ref={selectTriggerRef}
                data-slot="select-trigger"
                data-state={selectOpen ? 'open' : 'closed'}
                {...triggerEvents}
                aria-label={`${t('conversation.home.workspace')}: ${selectedWorkspaceName}`}
                data-context-control={variant === 'info' ? 'workspace' : undefined}
                className={`${controlClassName} ${triggerSurfaceClassName} focus-visible:border-primary/30 focus-visible:ring-2 focus-visible:ring-primary/10`}
              >
                {value}
              </SelectTrigger>
            </TooltipTrigger>
            <SelectContent
              position="popper"
              align="start"
              onPointerDownCapture={() => {
                selectionUsedPointerRef.current = true;
              }}
              onKeyDownCapture={() => {
                selectionUsedPointerRef.current = false;
              }}
              onCloseAutoFocus={(event) => {
                if (!selectionUsedPointerRef.current) return;
                event.preventDefault();
                selectTriggerRef.current?.blur();
                selectionUsedPointerRef.current = false;
              }}
            >
              {workspaces.map((workspace) => (
                <SelectItem key={workspace.projectId} value={workspace.projectId}>{workspace.name}</SelectItem>
              ))}
            </SelectContent>
          </Select>
        ) : (
          <TooltipTrigger asChild>
            <div
              {...triggerEvents}
              tabIndex={0}
              aria-label={`${t('conversation.home.workspace')}: ${selectedWorkspaceName}`}
              data-context-control={variant === 'info' ? 'workspace' : undefined}
              className={cn(controlClassName, triggerSurfaceClassName, 'focus-visible:border-primary/30 focus-visible:ring-2 focus-visible:ring-primary/10 focus-visible:outline-none')}
            >
              {value}
            </div>
          </TooltipTrigger>
        )}
        <TooltipContent
          side="top"
          sideOffset={6}
          className="max-w-[min(24rem,calc(100vw-2rem))] whitespace-normal break-words"
        >
          {selectedWorkspaceName}
        </TooltipContent>
      </Tooltip>
    </TooltipProvider>
  );
}

interface ConversationWorkspaceInfoBarProps extends ConversationWorkspaceControlProps {
  workLocation: ConversationWorkLocation;
  busy: boolean;
  onWorkLocationChange: (location: ConversationWorkLocation, projectId: string) => Promise<void> | void;
  showWorkLocation?: boolean;
  // remote decision e: when a remote task binding is active but no local workspace exists,
  // replace the workspace control with this hint guiding the user to add one first (send is
  // already disabled by canSubmit).
  emptyWorkspaceHint?: string;
  showBranch?: boolean;
  onBranchChange?: (branch: string | null) => void;
  onBranchMutationPendingChange?: (pending: boolean) => void;
}

export function ConversationWorkspaceInfoBar({
  projectId,
  workspaceName,
  workspaces,
  workLocation,
  busy,
  onWorkspaceChange,
  onWorkLocationChange,
  showWorkLocation = true,
  forceSelector = false,
  emptyWorkspaceHint,
  showBranch,
  onBranchChange,
  onBranchMutationPendingChange,
}: ConversationWorkspaceInfoBarProps) {
  const measuredContextRef = useWebviewMeasuredContainer<HTMLDivElement>('conversation-context');
  const { t } = useTranslation();
  const [checkingLocation, setCheckingLocation] = useState(false);
  const [locationMenuOpen, setLocationMenuOpen] = useState(false);
  const [locationTooltipOpen, setLocationTooltipOpen] = useState(false);
  const locationTriggerRef = useRef<HTMLButtonElement>(null);
  const locationMenuUsedPointerRef = useRef(false);

  const selectLocation = async (location: ConversationWorkLocation) => {
    if (checkingLocation || location === workLocation) return;
    setCheckingLocation(true);
    try {
      await onWorkLocationChange(location, projectId);
    } finally {
      setCheckingLocation(false);
    }
  };

  const LocationIcon = workLocation === 'worktree' ? GitFork : Laptop;
  const locationLabel = workLocation === 'worktree'
    ? t('conversation.home.workLocationWorktree')
    : t('conversation.home.workLocationMain');
  const branchVisible = showBranch ?? showWorkLocation;
  const selectedWorkspaceName = workspaces.find((workspace) => workspace.projectId === projectId)?.name ?? workspaceName;

  return (
    <TooltipProvider>
      <div
        ref={measuredContextRef}
        data-conversation-workspace-info="true"
        className={CONVERSATION_HOME_COMPOSER_LAYOUT.attachedInfoClassName}
      >
        <div
          aria-hidden="true"
          data-conversation-workspace-info-body="true"
          className="pointer-events-none absolute inset-y-0 left-12 right-12 bg-[var(--conversation-workspace-info-surface)]"
        />
        <svg
          aria-hidden="true"
          focusable="false"
          viewBox={CONVERSATION_WORKSPACE_INFO_CURVE_VIEW_BOX}
          preserveAspectRatio="none"
          data-conversation-workspace-info-curve="left"
          className="pointer-events-none absolute left-0 bottom-0 h-7 w-12 text-[var(--conversation-workspace-info-surface)]"
        >
          <path d={CONVERSATION_WORKSPACE_INFO_CURVE_PATH} fill="currentColor" />
        </svg>
        <svg
          aria-hidden="true"
          focusable="false"
          viewBox={CONVERSATION_WORKSPACE_INFO_CURVE_VIEW_BOX}
          preserveAspectRatio="none"
          data-conversation-workspace-info-curve="right"
          className="pointer-events-none absolute right-0 bottom-0 h-7 w-12 text-[var(--conversation-workspace-info-surface)]"
        >
          <path d={CONVERSATION_WORKSPACE_INFO_CURVE_PATH} fill="currentColor" transform="translate(48 0) scale(-1 1)" />
        </svg>
        <div data-conversation-workspace-info-controls="true" className="relative z-10 flex min-w-0 items-center gap-0">
          {workspaces.length === 0 && emptyWorkspaceHint ? (
            <span className="flex h-7 items-center rounded-md border border-dashed border-border/60 px-1.5 text-sm text-muted-foreground">
              {emptyWorkspaceHint}
            </span>
          ) : (
            <ConversationWorkspaceControl
              projectId={projectId}
              workspaceName={workspaceName}
              workspaces={workspaces}
              onWorkspaceChange={onWorkspaceChange}
              variant="info"
              forceSelector={forceSelector}
            />
          )}
          {showWorkLocation ? (
            <Tooltip
              open={locationTooltipOpen && !locationMenuOpen}
              onOpenChange={(open) => setLocationTooltipOpen(open && !locationMenuOpen)}
            >
              <DropdownMenu onOpenChange={(open) => {
                setLocationMenuOpen(open);
                setLocationTooltipOpen(false);
              }}>
                <TooltipTrigger asChild>
                  <DropdownMenuTrigger asChild>
                    <Button
                      ref={locationTriggerRef}
                      type="button"
                      variant={null}
                      size="sm"
                      disabled={busy || checkingLocation}
                      aria-label={`${t('conversation.home.workLocation')}: ${locationLabel}`}
                      data-conversation-work-location-trigger="true"
                      data-context-control="work-location"
                      onPointerDown={() => {
                        locationMenuUsedPointerRef.current = true;
                        setLocationTooltipOpen(false);
                      }}
                      onKeyDown={() => {
                        locationMenuUsedPointerRef.current = false;
                      }}
                      className={cn('h-7 w-7 min-w-0 shrink-0 gap-0 rounded-md px-0 text-sm font-normal has-[>svg]:px-0 @md/conversation-context:w-auto @md/conversation-context:shrink @md/conversation-context:gap-1.5 @md/conversation-context:px-1.5 @md/conversation-context:has-[>svg]:px-1.5', CONTEXT_CONTROL_INTERACTION_CLASS_NAME)}
                    >
                      {checkingLocation ? <Loader2 className="size-3.5 animate-spin text-current" /> : <LocationIcon className="size-3.5 text-current" />}
                      <span data-conversation-work-location-value="true" className="hidden truncate @md/conversation-context:inline">{locationLabel}</span>
                      <ChevronDown className="hidden size-4 text-muted-foreground opacity-50 @md/conversation-context:block" />
                    </Button>
                  </DropdownMenuTrigger>
                </TooltipTrigger>
                <DropdownMenuContent
                  align="start"
                  className="min-w-56"
                  onPointerDownCapture={() => {
                    locationMenuUsedPointerRef.current = true;
                  }}
                  onKeyDownCapture={() => {
                    locationMenuUsedPointerRef.current = false;
                  }}
                  onCloseAutoFocus={(event) => {
                    if (!locationMenuUsedPointerRef.current) return;
                    event.preventDefault();
                    locationTriggerRef.current?.blur();
                    locationMenuUsedPointerRef.current = false;
                  }}
                >
                  <div className="px-2 py-1.5 text-xs font-medium text-muted-foreground">
                    {t('conversation.home.workLocation')}
                  </div>
                  <DropdownMenuItem onSelect={() => { void selectLocation('main'); }}>
                    <Laptop className="size-4" />
                    <span>{t('conversation.home.workLocationMain')}</span>
                    {workLocation === 'main' ? <Check className="ml-auto size-4" /> : null}
                  </DropdownMenuItem>
                  <DropdownMenuItem onSelect={() => { void selectLocation('worktree'); }}>
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <span className="flex min-w-0 flex-1 items-center gap-2">
                          <GitFork className="size-4" />
                          <span>{t('conversation.home.workLocationNewWorktree')}</span>
                        </span>
                      </TooltipTrigger>
                      <TooltipContent side="right">{t('conversation.home.worktreeTip')}</TooltipContent>
                    </Tooltip>
                    {workLocation === 'worktree' ? <Check className="ml-auto size-4" /> : null}
                  </DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
              <TooltipContent side="top" sideOffset={6}>
                {t('conversation.home.workLocation')}: {locationLabel}
              </TooltipContent>
            </Tooltip>
          ) : null}
          {branchVisible ? (
            <GitBranchSelector
              projectId={projectId}
              workspaceName={selectedWorkspaceName}
              disabled={busy || checkingLocation}
              responsiveContext
              onBranchChange={onBranchChange}
              onMutationPendingChange={onBranchMutationPendingChange}
            />
          ) : null}
        </div>
      </div>
    </TooltipProvider>
  );
}

export function ConversationComposer({
  projectId,
  workspaceName,
  workspaces,
  runMode: workspaceRunMode,
  runModeRead,
  onRetryRunMode,
  agentRegistry,
  workflowTemplates,
  profiles,
  busy,
  inlineContentMaxBytes,
  initialScheduledMode = false,
  scheduledTaskCreated = false,
  workLocation,
  onRunModeChange,
  onLoadProfiles,
  onSubmit,
  onCreateScheduledTask,
  onScheduledTaskCreated,
  onOpenAgentManagement,
  onOpenComposerManagement,
  onOpenScheduledTasks,
  onOpenRunModeSettings,
  onWorkflowRepairTargetChange,
  onWorkspaceChange,
  onWorkLocationChange,
  onScheduledModeExit,
  connectionAttach,
}: ConversationComposerProps) {
  const measuredComposerRef = useWebviewMeasuredContainer<HTMLDivElement>('conversation-composer');
  const { t } = useTranslation();
  const composerDraft = useConversationComposerDraft();
  const liveRemote = useRef(composerDraft.draft.remote);
  useLayoutEffect(() => {
    liveRemote.current = composerDraft.draft.remote;
    return () => { liveRemote.current = null; };
  }, [composerDraft.draft.remote]);
  // Generation is a Direct draft, not a change to the workspace's preferred run mode.
  const forgeDraft = composerDraft.draft.forge !== null;
  const runMode = useMemo(() => forgeDraft && workspaceRunMode.mode !== 'direct'
    ? { ...workspaceRunMode, mode: 'direct' as const } : workspaceRunMode, [forgeDraft, workspaceRunMode]);
  const readOnly = useReadOnlyExperience();
  const content = composerDraft.draft.content;
  const setContent = composerDraft.setContent;
  const scheduledMode = composerDraft.draft.submission.kind === 'scheduled-task';
  const scheduledConfig = composerDraft.draft.submission.kind === 'scheduled-task'
    ? composerDraft.draft.submission.config
    : null;
  const [selectedAgent, setSelectedAgent] = useState(runMode.autoConfig?.agentType ?? '');
  const [selectedModel, setSelectedModel] = useState(runMode.autoConfig?.modelId ?? '');
  const [selectedPermissionMode, setSelectedPermissionMode] = useState(runMode.autoConfig?.permissionMode ?? '');
  const [selectedAutoAccept, setSelectedAutoAccept] = useState(Boolean(runMode.autoConfig?.autoAccept));
  const [selectedConfigOptions, setSelectedConfigOptions] = useState<Record<string, string>>(runMode.autoConfig?.configOptions ?? {});
  const [selectedModelBoundOverrides, setSelectedModelBoundOverrides] = useState<Record<string, Record<string, string>>>(runMode.autoConfig?.modelBoundOverrides ?? {});
  const [globalGoal, setGlobalGoal] = useState(runMode.autoConfig?.globalGoal ?? '');
  const [workflowTemplateId, setWorkflowTemplateId] = useState(runMode.workflowTemplateId ?? '');
  const [runModeError, setRunModeError] = useState<string | null>(null);
  const [contextError, setContextError] = useState<string | null>(null);
  const [pendingSubmit, setPendingSubmit] = useState(false);
  const submittingAttachments = pendingSubmit || (composerDraft.draft.remote !== null && composerDraft.sendingRemote === composerDraft.draft.remote);
  const [branchSelection, setBranchSelection] = useState<{ projectId: string; branch: string } | null>(null);
  const [branchMutationPending, setBranchMutationPending] = useState(false);
  const previousInitialScheduledModeRef = useRef(initialScheduledMode);
  const initialScheduledModeOpenedRef = useRef(false);
  const rightWorkspace = useOptionalRightWorkspace();
  const workspaceFileReferenceBridge = useWorkspaceFileReferenceBridge();
  const composerTextareaRef = useRef<HTMLTextAreaElement>(null);
  const rolePicker = useRef<{ open: () => void }>(null);
  const {
    attachments,
    fileError,
    fileInputRef,
    pickFiles,
    handleFilesFromInput,
    removeAttachment,
    clearAttachments,
    resolveAttachmentPaths,
    dropZoneHandlers,
    handlePaste,
  } = useAttachmentPicker({
    attachments: [composerDraft.draft.attachments, composerDraft.setAttachments],
    inlineContentMaxBytes,
  });

  const openComposerAttachment = useCallback((attachment: import('@/lib/attachment-service').AttachmentItem) => {
    if (!rightWorkspace?.scopeKey) return;
    const key = draftAttachmentWorkspaceResourceKey(rightWorkspace.scopeKey, attachment.id);
    const existing = rightWorkspace.tabs.find((tab) => tab.key === key);
    void rightWorkspace.openResource(existing?.kind === 'draft-attachment' ? existing : createDraftAttachmentWorkspaceResource({
      scopeKey: rightWorkspace.scopeKey,
      projectId,
      attachment,
    }));
  }, [projectId, rightWorkspace]);

  const closeComposerAttachmentPreview = useCallback((attachment: import('@/lib/attachment-service').AttachmentItem) => {
    if (!rightWorkspace?.scopeKey) return;
    void rightWorkspace.closeTab(draftAttachmentWorkspaceResourceKey(rightWorkspace.scopeKey, attachment.id));
  }, [rightWorkspace]);

  const removeComposerAttachment = useCallback((id: string) => {
    const attachment = attachments.find((item) => item.id === id);
    if (attachment) closeComposerAttachmentPreview(attachment);
    removeAttachment(id);
  }, [attachments, closeComposerAttachmentPreview, removeAttachment]);

  const clearComposerAttachments = useCallback(() => {
    attachments.forEach(closeComposerAttachmentPreview);
    clearAttachments();
  }, [attachments, clearAttachments, closeComposerAttachmentPreview]);

  const handleBranchChange = useCallback((branch: string | null) => {
    setBranchSelection((current) => {
      if (!branch) return current === null ? current : null;
      if (current?.projectId === projectId && current.branch === branch) return current;
      return { projectId, branch };
    });
  }, [projectId]);

  const handleWorkspaceChange = useCallback((nextProjectId: string) => {
    onWorkspaceChange(nextProjectId);
  }, [onWorkspaceChange]);

  useWindowDragGuard();

  const isAuto = runMode.mode === 'auto';
  const isDirect = runMode.mode === 'direct';
  const showRunModeManagement = canOpenRunModeManagement(runMode.mode);
  const openRunModeSettings = () => onOpenRunModeSettings(isAuto ? 'auto' : 'workflow');
  const autoStrategy = runMode.autoConfig?.agentStrategy ?? 'fixed';
  const isDynamicAuto = autoStrategy === 'dynamic';
  // After a remote task is prefilled via "click to run", the draft carries a remote binding.
  // While bound, the workspace dropdown is force-shown (decision d) so the local landing
  // workspace becomes an explicit choice; with zero local workspaces, send is disabled and the
  // user is guided to add one first (decision e).
  const remoteBinding = composerDraft.draft.remote;
  const workspaceFiles = composerDraft.draft.workspaceFiles;
  const setComposerWorkspaceFiles = composerDraft.setWorkspaceFiles;
  const attachmentsRef = useRef(composerDraft.draft.attachments);
  const workspaceFilesRef = useRef(workspaceFiles);
  const quotes = composerDraft.draft.quotes;
  const setComposerQuotes = composerDraft.setQuotes;
  const quotesRef = useRef(quotes);
  useEffect(() => {
    attachmentsRef.current = composerDraft.draft.attachments;
  }, [composerDraft.draft.attachments]);
  useEffect(() => {
    workspaceFilesRef.current = workspaceFiles;
  }, [workspaceFiles]);
  useEffect(() => {
    quotesRef.current = quotes;
  }, [quotes]);

  const addQuote = useCallback((draft: ComposerQuoteDraft, focus: boolean) => {
    const result = addComposerQuote(quotesRef.current, { ...draft, id: crypto.randomUUID() });
    if (!result.ok) {
      setContextError(composerQuoteFailureMessage(t, result));
      return false;
    }
    quotesRef.current = result.quotes;
    setComposerQuotes(result.quotes);
    setContextError(null);
    if (focus) requestAnimationFrame(() => composerTextareaRef.current?.focus());
    return true;
  }, [setComposerQuotes, t]);

  const addWorkspaceFile = useCallback((
    reference: ComposerWorkspaceFileRef,
    focus: boolean,
  ): AddWorkspaceFileRefResult => {
    const result = addComposerWorkspaceFile(
      workspaceFilesRef.current,
      attachmentsRef.current.length,
      reference,
    );
    if (!result.ok) {
      if (result.code === 'composer.context.limit-exceeded') {
        setContextError(
          t('errors.composer.context-limit-exceeded', { max: result.max }),
        );
        return { kind: 'limit-exceeded', max: result.max };
      }
      return { kind: 'duplicate' };
    }
    workspaceFilesRef.current = result.workspaceFiles;
    setComposerWorkspaceFiles(result.workspaceFiles);
    setContextError(null);
    if (focus) requestAnimationFrame(() => composerTextareaRef.current?.focus());
    return { kind: 'added' };
  }, [setComposerWorkspaceFiles, t]);

  useEffect(() => workspaceFileReferenceBridge.register({
    addQuote: (draft, options) => addQuote(draft, options.isDocked) ? { kind: 'added' } : { kind: 'rejected' },
    addWorkspaceFileRef: (reference, options) => addWorkspaceFile(reference, options.isDocked),
  }), [addQuote, addWorkspaceFile, workspaceFileReferenceBridge]);

  // Terminal selection → conversation quote (connection → conversation).
  // The conversation-home composer never goes through ACPChatDialog, and
  // ACPChatDialog used to be the ONLY subscriber of the quote bus — quoting
  // from a terminal while on the home page was silently dropped. Subscribe
  // here as well so both composers receive terminal quotes. Under the
  // read-only experience the quote still lands in the chip list (visible,
  // removable); only sending is disabled — same as file references.
  useEffect(() => onTerminalQuote(({ text }) => {
    addQuote(
      {
        source: { kind: 'agentMessage', messageKey: `terminal:${Date.now()}` },
        text,
      },
      false,
    );
  }), [addQuote]);

  const openWorkspaceFile = useCallback((file: ComposerWorkspaceFileRef) => {
    if (!rightWorkspace?.scopeKey) return;
    // A new conversation has no session worktree yet; its references live in the project root.
    void openWorkspaceFileReference(file, rightWorkspace.scopeKey, rightWorkspace.openResource, workspaceRootRef(file.projectId, null))
      .then(() => setContextError(null))
      .catch(error => setContextError(displayAppError(t, error)));
  }, [rightWorkspace, t]);
  const remoteActive = remoteBinding !== null;
  const connection = !readOnly && !remoteActive && !scheduledMode ? connectionAttach : undefined;
  const connectionContext = useComposerConnectionContext(projectId, connection, busy || submittingAttachments);
  const hasLocalWorkspaces = workspaces.length > 0;
  const scheduledSummary = scheduledConfig
    ? formatScheduledScheduleInput(t, scheduledConfig.schedule)
    : t('scheduled.composer.unconfigured');
  const canSubmitBase = !readOnly
    && !busy
    && !runModeRead
    && !submittingAttachments
    && !branchMutationPending
    && !(remoteActive && !hasLocalWorkspaces);
  const scheduledConfigResourceKey = rightWorkspace?.scopeKey
    ? scheduledTaskConfigWorkspaceResourceKey(rightWorkspace.scopeKey)
    : null;

  const closeScheduledConfig = useCallback(() => {
    if (scheduledConfigResourceKey) void rightWorkspace?.closeTab(scheduledConfigResourceKey);
  }, [rightWorkspace?.closeTab, scheduledConfigResourceKey]);

  const openScheduledConfig = useCallback(() => {
    if (!rightWorkspace?.scopeKey || !scheduledConfigResourceKey) return;
    composerDraft.enterScheduledTask();
    void rightWorkspace.openResource({
      kind: 'scheduled-task-config',
      key: scheduledConfigResourceKey,
      scopeKey: rightWorkspace.scopeKey,
      title: t('scheduled.dialog.title'),
      description: t('scheduled.composer.configure'),
      attention: false,
    });
  }, [composerDraft.enterScheduledTask, rightWorkspace, scheduledConfigResourceKey, t]);

  const exitScheduledMode = useCallback(() => {
    composerDraft.exitScheduledTask();
    closeScheduledConfig();
    onScheduledModeExit?.();
  }, [closeScheduledConfig, composerDraft.exitScheduledTask, onScheduledModeExit]);

  useEffect(() => {
    const wasInitiallyScheduled = previousInitialScheduledModeRef.current;
    previousInitialScheduledModeRef.current = initialScheduledMode;
    if (!initialScheduledMode) {
      initialScheduledModeOpenedRef.current = false;
      if (wasInitiallyScheduled) {
        composerDraft.exitScheduledTask();
        closeScheduledConfig();
      }
      return;
    }
    composerDraft.enterScheduledTask();
    if (initialScheduledModeOpenedRef.current || !rightWorkspace?.scopeKey) return;
    initialScheduledModeOpenedRef.current = true;
    openScheduledConfig();
  }, [closeScheduledConfig, composerDraft.enterScheduledTask, composerDraft.exitScheduledTask, initialScheduledMode, openScheduledConfig, rightWorkspace?.scopeKey]);

  const renderScheduledConfig = useCallback((resource: RightWorkspaceResource) => (
    resource.kind === 'scheduled-task-config' ? (
      <ScheduledTaskDialog
        allowContinuous={isDirect}
        open
        presentation="workspace"
        onOpenChange={(open) => { if (!open) closeScheduledConfig(); }}
        draftConfig={scheduledConfig}
        onSave={async (config) => { composerDraft.setScheduledTaskConfig(config); }}
      />
    ) : null
  ), [closeScheduledConfig, composerDraft.setScheduledTaskConfig, isDirect, scheduledConfig]);

  useEffect(() => {
    if (!rightWorkspace) return;
    return rightWorkspace.registerResourceRenderer('scheduled-task-config', renderScheduledConfig);
  }, [renderScheduledConfig, rightWorkspace?.registerResourceRenderer]);

  const agentOptions = useMemo(() => selectableAgentOptions(agentRegistry, t), [agentRegistry, t]);
  const directAgentGroups = useMemo(() => groupSelectableAgentOptions(agentOptions), [agentOptions]);
  const agents = useMemo(
    () => agentOptions.filter((item) => item.selectable).map((item) => item.agent),
    [agentOptions],
  );
  const selectedAgentObj = agents.find((a) => a.agentType === selectedAgent);
  const { config: directConfig, modelFallback } = resolveDirectDraftConfig(
    runMode,
    composerDraft.draft.directSelectionsByProject?.get(projectId),
    forgeDraft ? 'forge' : 'conversation',
    runModeRead ? undefined : agents[0]?.agentType,
  );
  const selectedDirectAgent = directConfig?.agentType ?? '';
  const selectedDirectModel = directConfig?.modelId ?? '';
  const selectedDirectPermissionMode = directConfig?.permissionMode ?? '';
  const selectedDirectAutoAccept = Boolean(directConfig?.autoAccept);
  const selectedDirectConfigOptions = directConfig?.configOptions ?? {};
  const selectedDirectModelBoundOverrides = directConfig?.modelBoundOverrides ?? {};
  const directIssue = isDirect && !runModeRead && agentRegistry && selectedDirectAgent
    ? validateDirectConfig(directConfig, agentRegistry, t)[0] : undefined;
  const selectedDirectAgentObj = agents.find((agent) => agent.agentType === selectedDirectAgent);
  const directModels = selectedDirectAgentObj?.supportedModels ?? [];
  const directPermissionModes = selectedDirectAgentObj?.supportedModes ?? [];
  const models = selectedAgentObj?.supportedModels ?? [];
  const permissionModes = selectedAgentObj?.supportedModes ?? [];
  const autoPermissionModes = permissionModes;
  const templates = workflowTemplates?.templates ?? [];
  const selectedWorkflowTemplateId = workflowTemplateId || runMode.workflowTemplateId || undefined;
  const selectedWorkflowTemplate = templates.find((template) => template.id === selectedWorkflowTemplateId);
  const showOptionalEntryToggle = shouldShowOptionalEntryToggle(runMode.mode, selectedWorkflowTemplate);
  const includeOptionalEntry = includeOptionalEntryForSubmit(runMode, selectedWorkflowTemplate);
  const renderDirectAgentOption = ({ agent, selectable, reason }: SelectableAgentOption) => (
    <Tooltip key={agent.agentType}>
      <TooltipTrigger asChild>
        <span>
          <TabsTrigger
            value={agent.agentType}
            aria-label={agent.displayName}
            disabled={!selectable || Boolean(runModeRead)}
            className={CONVERSATION_HOME_COMPOSER_LAYOUT.agentOptionClassName}
          >
            <AgentIcon iconKey={agent.iconKey} className="size-5" />
            {selectedDirectAgent === agent.agentType ? (
              <span className="max-w-36 truncate text-xs">{agent.displayName}</span>
            ) : null}
          </TabsTrigger>
        </span>
      </TooltipTrigger>
      <TooltipContent>{reason || agent.displayName}</TooltipContent>
    </Tooltip>
  );
  const workspacePath = workspaces.find((workspace) => workspace.projectId === projectId)?.workspacePath;
  const commandAgentType = isDirect
    ? selectedDirectAgentObj?.agentType
    : isAuto && !isDynamicAuto
      ? selectedAgentObj?.agentType
      : null;
  const agentCommands = useAgentCommands(commandAgentType, workspacePath, null, projectId);
  const slashCatalog = useMemo(
    () => buildSlashCatalog(
      t('acp.slashAgentGroup'),
      // A role is a Direct conversation input; Workflow and AUTO nodes use their own profiles.
      isDirect ? profiles : [],
      agentCommands.commands,
      agentCommands.skills,
    ),
    [agentCommands.commands, agentCommands.skills, isDirect, profiles, t],
  );
  const mentionLabels = useMentionMenuLabels();
  const mentionRoot = useMemo(() => (projectId ? workspaceRootRef(projectId, null) : null), [projectId]);
  const slashCommands = useSlashCommandController({
    input: content,
    groups: slashCatalog,
    agentCommands: readOnly ? undefined : agentCommands,
    contextKey: agentCommands.catalogKey,
    onInputChange: setContent,
    onRole: item => composerDraft.setRole(catalogRoleSnapshot(item)),
    textareaRef: composerTextareaRef,
    mention: {
      // A new conversation's prompt resolves references against the project root.
      root: mentionRoot,
      labels: mentionLabels,
      onSelectWorkspaceFile: entry => projectId
        ? addWorkspaceFile(composerWorkspaceFileRefFromEntry(projectId, entry), false)
        : { kind: 'unavailable' },
    },
  });
  const committedSlashCommand = useMemo(
    () => leadingNativeCommand(
      content,
      slashCommands.catalogItems,
      slashCommands.selectedIdentity,
    ),
    [content, slashCommands.catalogItems, slashCommands.selectedIdentity],
  );
  const selectedRole = isDirect ? composerDraft.draft.role : null;
  const missingSkill = unavailableSkill(content, agentCommands.skills ?? []);
  const canSubmit = !missingSkill && canSubmitBase && !(isDirect && (!agentRegistry || !selectedDirectAgent || directIssue)) && hasUserPromptPayload(
    slashSendableText(content, committedSlashCommand),
    attachments.length,
    selectedRole,
    workspaceFiles.length,
  );
  const canCreateScheduledTask = canSubmit && Boolean(onCreateScheduledTask);
  const slashAgentIconKey = isDirect
    ? selectedDirectAgentObj?.iconKey
    : selectedAgentObj?.iconKey;
  const visibleContent = committedSlashCommand?.suffix ?? content;
  // The remote binding chip and the committed slash-command label are both leading adornments at
  // the very front of the body and may coexist (a remote-task draft plus a committed `@role` is a
  // legal combination — see ComposerLeadingAdornment). The shared slot measures its total width
  // for the first-line text indent; wrapped lines return to the left edge (standard CSS
  // text-indent behavior, which only affects the first line).
  const committedInputLayout = useLeadingAdornmentTextIndent(
    Boolean(committedSlashCommand) || remoteBinding !== null || composerDraft.draft.forge !== null,
  );

  const inputScrollRef = useRef<HTMLDivElement | null>(null);
  const resize = useComposerResize({
    getBaseHeight: () => inputScrollRef.current?.getBoundingClientRect().height ?? 0,
    scope: 'home',
  });

  useEffect(() => {
    setSelectedAgent(runMode.autoConfig?.agentType ?? '');
    setSelectedModel(runMode.autoConfig?.modelId ?? '');
    setSelectedPermissionMode(runMode.autoConfig?.permissionMode ?? '');
    setSelectedAutoAccept(Boolean(runMode.autoConfig?.autoAccept));
    setSelectedConfigOptions(runMode.autoConfig?.configOptions ?? {});
    setSelectedModelBoundOverrides(runMode.autoConfig?.modelBoundOverrides ?? {});
    setGlobalGoal(runMode.autoConfig?.globalGoal ?? '');
    setWorkflowTemplateId(runMode.workflowTemplateId ?? workflowTemplates?.lastUsedTemplateId ?? workflowTemplates?.templates[0]?.id ?? '');
  }, [runMode.autoConfig, runMode.workflowTemplateId, workflowTemplates]);

  const updateDirectConfig = (config: ConversationDirectConfigVm, preference = config) => {
    setRunModeError(null);
    composerDraft.selectDirect(projectId, config);
    onRunModeChange({
      mode: 'direct',
      directConfig: preference,
      directPreferences: {
        ...runMode.directPreferences,
        [preference.agentType]: preference,
      },
    }, projectId);
  };

  const probeSelection = useProbeSelectedAgent(projectId);
  const selectDirectAgent = (agentType: string) => {
    probeSelection(agentType);
    const remembered = directConfigForAgent(runMode, agentType);
    updateDirectConfig(remembered);
  };

  const updateDirectPermission = (patch: Pick<ConversationDirectConfigVm, 'permissionMode' | 'autoAccept'>) => {
    if (!directConfig) return;
    updateDirectConfig({ ...directConfig, ...patch }, { ...directConfigForAgent(runMode, directConfig.agentType), ...patch });
  };

  const patchedValue = <K extends keyof ConversationAutoConfigVm>(
    patch: Partial<ConversationAutoConfigVm>,
    key: K,
    fallback: ConversationAutoConfigVm[K] | undefined,
  ): ConversationAutoConfigVm[K] | undefined => (
    Object.prototype.hasOwnProperty.call(patch, key) ? patch[key] : fallback
  );

  const autoConfigWithSession = (patch: Partial<ConversationAutoConfigVm> = {}): ConversationAutoConfigVm => {
    const base = runMode.autoConfig ?? { agentType: selectedAgent };
    const nextAgent = patchedValue(patch, 'agentType', selectedAgent);
    const nextModel = patchedValue(patch, 'modelId', selectedModel);
    const nextPermissionMode = patchedValue(patch, 'permissionMode', selectedPermissionMode);
    const nextAutoAccept = patchedValue(patch, 'autoAccept', selectedAutoAccept);
    const nextConfigOptions = patchedValue(patch, 'configOptions', selectedConfigOptions);
    const nextModelBoundOverrides = patchedValue(patch, 'modelBoundOverrides', selectedModelBoundOverrides);
    const nextGlobalGoal = patchedValue(patch, 'globalGoal', globalGoal);
    if (isDynamicAuto) {
      return {
        ...base,
        agentStrategy: 'dynamic',
        agentType: base.agentType || base.bootstrapAgentType || nextAgent || '',
        ...patch,
        configOptions: undefined,
        modelBoundOverrides: undefined,
        globalGoal: optionalRunModeText(nextGlobalGoal),
      };
    }
    return {
      ...base,
      agentStrategy: 'fixed',
      ...patch,
      agentType: nextAgent || '',
      modelId: nextModel || undefined,
      permissionMode: nextPermissionMode || undefined,
      autoAccept: nextAutoAccept || undefined,
      configOptions: nextConfigOptions,
      modelBoundOverrides: nextModelBoundOverrides,
      globalGoal: optionalRunModeText(nextGlobalGoal),
    };
  };

  const updateAutoSession = (patch: Partial<ConversationAutoConfigVm>) => {
    onRunModeChange({ mode: 'auto', autoConfig: autoConfigWithSession(patch) }, projectId);
  };

  const directConfigForSubmit = () => {
    if (!isDirect || !directConfig) return undefined;
    const configOptions = selectedDirectAgentObj
      ? normalizeConfigOptionOverrides(selectedDirectAgentObj, selectedDirectConfigOptions, selectedDirectModel).configOptions
      : selectedDirectConfigOptions;
    return normalizeConversationDirectConfigForSubmit({
      ...directConfig,
      configOptions,
      modelBoundOverrides: rememberAcpModelBoundOverrides(
        selectedDirectModelBoundOverrides,
        selectedDirectModel,
        configOptions,
      ),
    });
  };

  const handleSubmit = async () => {
    if (!canSubmit) return;
    const role = selectedRole;
    const forgeBinding = composerDraft.draft.forge;
    const forgeProjectMismatch = forgeBinding !== null && forgeBinding.sourceProjectId !== projectId;
    const trimmed = slashSendableText(content, committedSlashCommand).trim();
    const inputBase: ConversationCreateInput = {
      projectId,
      content: trimmed,
      runMode: runMode.mode,
      workflowTemplateId: isAuto || isDirect ? undefined : selectedWorkflowTemplateId,
      includeOptionalEntry,
      directConfig: directConfigForSubmit(),
      autoConfig: isAuto
        ? normalizeConversationAutoConfigForSubmit(autoConfigWithSession(
          !isDynamicAuto && selectedAgentObj
            ? { configOptions: normalizeConfigOptionOverrides(
              selectedAgentObj,
              selectedConfigOptions,
              selectedModel,
            ).configOptions }
            : {},
        ))
        : undefined,
      workLocation,
      selectedBranch: workLocation === 'worktree' && branchSelection?.projectId === projectId
        ? branchSelection.branch
        : undefined,
      ...(role ? { role } : {}),
      workspaceFiles: workspaceFiles.map(({ source }) => source),
      quotes,
      // Forge binding: a forge session must live in the project that owns its source (the source
      // session and project-scoped material are only addressable there). A draft that still carries
      // the forge tag after switching workspace is blocked with a message, never sent as a plain
      // conversation.
      ...(forgeBinding && !forgeProjectMismatch
        ? {
            ...(forgeBinding.sourceTaskId
              ? { forgeSourceTaskId: forgeBinding.sourceTaskId }
              : {}),
            ...(forgeBinding.sourceSession
              ? { forgeSourceSession: forgeBinding.sourceSession }
              : {}),
            ...(forgeBinding.sourceItems && forgeBinding.sourceItems.length > 0
              ? { forgeSourceItems: forgeBinding.sourceItems }
              : {}),
            ...(forgeBinding.sourceTemplateId
              ? { forgeSourceTemplateId: forgeBinding.sourceTemplateId }
              : {}),
          }
        : {}),
    };
    if (remoteBinding) {
      if (!composerDraft.beginRemoteSend(remoteBinding)) return;
    } else setPendingSubmit(true);
    try {
      const localIssues = [
        ...(forgeProjectMismatch ? [t('conversation.composer.forgeProjectMismatch')] : []),
        // A forge session is a conversational session: the backend only accepts Direct mode, so
        // report it here instead of waiting for the command to fail.
        ...(forgeBinding && runMode.mode !== 'direct' ? [t('conversation.composer.forgeRequiresDirect')] : []),
        ...(isDirect
          ? validateDirectConfig(inputBase.directConfig, agentRegistry, t)
          : isAuto
            ? validateAutoConfig(inputBase.autoConfig, agentRegistry, workflowTemplates, t)
            : await validateWorkflowTemplateForConversationStartWithFreshProfiles(
              inputBase.workflowTemplateId,
              agentRegistry,
              profiles,
              onLoadProfiles,
              workflowTemplates,
              t,
            )),
      ];
      if (localIssues.length > 0) {
        if (remoteBinding && liveRemote.current !== remoteBinding) return;
        if (!isDirect && !isAuto) {
          onWorkflowRepairTargetChange?.(workflowRepairTargetForTemplate(
            inputBase.workflowTemplateId,
            agentRegistry,
            profiles,
            workflowTemplates,
            t,
          ));
        }
        setRunModeError(localIssues.join('\n'));
        return;
      }
      const paths = await resolveAttachmentPaths();
      if (!remoteBinding || liveRemote.current === remoteBinding) setRunModeError(null);
      // Forward the draft's remote binding to onSubmit: the caller routes remote task vs. local
      // new conversation accordingly. The composer itself makes no decision here — it only forwards.
      const submitError = await onSubmit(
        {
          ...inputBase,
          attachmentPaths: paths.length > 0 ? paths : undefined,
        },
        remoteBinding,
        attachments.map(({ id, name }) => ({ id, name })),
      );
      if (submitError) {
        if (!remoteBinding || liveRemote.current === remoteBinding) setRunModeError(submitError);
        return;
      }
      // The shared draft boundary survives this composer. Consume the sent binding, never its replacement.
      composerDraft.reset(remoteBinding ?? undefined);
      if (!remoteBinding || liveRemote.current === remoteBinding) setContextError(null);
    } catch {
      // Attachment hook owns the user-facing file error.
    } finally {
      if (remoteBinding) composerDraft.finishRemoteSend(remoteBinding);
      else setPendingSubmit(false);
    }
  };

  const scheduledConversationInput = () => {
    const role = selectedRole;
    return {
      projectId,
      content: slashSendableText(content, committedSlashCommand).trim(),
      runMode: runMode.mode,
      workflowTemplateId: isAuto || isDirect ? undefined : selectedWorkflowTemplateId,
      includeOptionalEntry,
      directConfig: directConfigForSubmit(),
      autoConfig: isAuto ? normalizeConversationAutoConfigForSubmit(autoConfigWithSession()) : undefined,
      ...(role ? { role } : {}),
      workspaceFiles: workspaceFiles.map(({ source }) => source),
      quotes,
    };
  };

  const createScheduledTask = async () => {
    if (!canCreateScheduledTask || !onCreateScheduledTask) return;
    if (!scheduledConfig) {
      openScheduledConfig();
      return;
    }
    const inputBase = scheduledConversationInput();
    const localIssues = await validateScheduledConversationInput(inputBase, {
      agentRegistry,
      workflowTemplates,
      profiles,
      loadProfiles: onLoadProfiles,
      t,
    });
    if (localIssues.length > 0) {
      setRunModeError(localIssues.join('\n'));
      return;
    }
    setPendingSubmit(true);
    try {
      const paths = await resolveAttachmentPaths();
      await onCreateScheduledTask({ ...inputBase, ...scheduledConfig, attachmentPaths: paths.length ? paths : undefined });
      attachments.forEach(closeComposerAttachmentPreview);
      composerDraft.reset();
      onScheduledTaskCreated?.();
      exitScheduledMode();
      setRunModeError(null);
      setContextError(null);
    } catch (error) {
      setRunModeError(displayAppError(t, error));
    } finally {
      setPendingSubmit(false);
    }
  };

  // Drop the remote binding (claim-at-send): the click only read the requirement without claiming
  // the task, so removing the chip is a purely local unbind — the server is untouched (the task
  // stays queued). Body text and attachments are kept: the draft degrades to a normal local
  // conversation (send goes through create_conversation_run).
  const handleUnbindRemoteTask = useCallback(() => {
    if (!composerDraft.draft.remote) return;
    composerDraft.clearRemote();
  }, [composerDraft]);

  // Drop the forge binding (claim-at-send, same as the remote binding): body text is kept and the
  // draft degrades to a normal local conversation.
  const handleUnbindForge = useCallback(() => {
    if (!composerDraft.draft.forge) return;
    composerDraft.clearForge();
  }, [composerDraft]);

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (slashCommands.onKeyDown(e as React.KeyboardEvent<HTMLTextAreaElement>)) return;
    // The remote binding chip is a leading adornment at the very front of the body; the Backspace
    // removal rule lives in shouldBackspaceClearRemoteBinding: the chip is deleted only when the
    // cursor sits at the very start with no selection (mimicking deleting the first token); all
    // other cases delete a character normally. When a slash command is committed, the slash
    // controller takes over. Forge chip follows the same rule.
    if (shouldBackspaceClearRemoteBinding({
      key: e.key,
      remoteActive: remoteActive || composerDraft.draft.forge !== null,
      hasCommittedSlashCommand: Boolean(committedSlashCommand),
      selectionStart: composerTextareaRef.current?.selectionStart ?? -1,
      selectionEnd: composerTextareaRef.current?.selectionEnd ?? -1,
    })) {
      e.preventDefault();
      if (remoteActive) handleUnbindRemoteTask();
      else handleUnbindForge();
      return;
    }
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      void (scheduledMode ? createScheduledTask() : handleSubmit());
    }
  };

  return (
    <>
      <div
        ref={measuredComposerRef}
        data-conversation-composer="quick"
        data-attachment-dropzone="true"
        className={CONVERSATION_HOME_COMPOSER_LAYOUT.containerClassName}
        {...(readOnly ? { onDragOver: (event: React.DragEvent) => event.preventDefault(), onDrop: (event: React.DragEvent) => event.preventDefault() } : dropZoneHandlers)}
      >
        {scheduledMode ? (
          <div className="flex min-h-8 items-center gap-2 px-2 text-xs text-muted-foreground">
            <AlarmClock className="size-4 text-foreground" />
            <span className="truncate"><strong className="font-medium text-foreground">{scheduledSummary}</strong> · {t('scheduled.composer.creating')}</span>
            <Tooltip>
              <TooltipTrigger asChild>
                <Button variant="ghost" size="icon" className="ml-auto size-7 rounded-md" aria-label={t('scheduled.composer.exit')} onClick={exitScheduledMode}><X className="size-3.5" /></Button>
              </TooltipTrigger>
              <TooltipContent>{t('scheduled.composer.exit')}</TooltipContent>
            </Tooltip>
          </div>
        ) : null}
        {/* Main text input */}
        <div className={CONVERSATION_HOME_COMPOSER_LAYOUT.attachedInfoRailClassName}>
          <ConversationWorkspaceInfoBar
            projectId={projectId}
            workspaceName={workspaceName}
            workspaces={workspaces}
            workLocation={workLocation}
            busy={busy || submittingAttachments}
            onWorkspaceChange={handleWorkspaceChange}
            onWorkLocationChange={onWorkLocationChange}
            showWorkLocation={!scheduledMode}
            forceSelector={remoteActive}
            emptyWorkspaceHint={remoteActive ? t('conversation.composer.remoteNeedLocalWorkspace') : undefined}
            showBranch={!scheduledMode && !readOnly}
            onBranchChange={handleBranchChange}
            onBranchMutationPendingChange={setBranchMutationPending}
          />
          {/* maxHeight=null: autosize is uncapped and the textarea never scrolls itself;
              scrolling is owned by the inputScrollContainerClassName wrapper below, so the
              chip / slash tag scroll away with the first content line instead of floating. */}
          <PromptInput
          value={visibleContent}
          onValueChange={(value) => slashCommands.onUserInput(`${committedSlashCommand?.prefix ?? ''}${value}`)}
          maxHeight={null}
          onSubmit={() => { void handleSubmit(); }}
          disabled={readOnly || busy || submittingAttachments || branchMutationPending}
          className={cn(
            'group/composer',
            CONVERSATION_HOME_COMPOSER_LAYOUT.promptInputClassName,
            slashCommands.isOpen && 'z-50',
          )}
        >
          {!readOnly ? <ComposerResizeHandle resize={resize} /> : null}
          <ComposerContextArea
            connectionContext={connectionContext.content}
            attachments={attachments}
            remoteAttachments={remoteBinding ? {
              items: remoteBinding.attachments,
              excludedIds: remoteBinding.excludedAttachmentIds,
              disabled: readOnly || busy || submittingAttachments,
              onSetExcluded: (id, excluded) => composerDraft.setRemoteAttachmentExcluded(remoteBinding, id, excluded),
            } : undefined}
            quotes={quotes}
            workspaceFiles={workspaceFiles}
            error={missingSkill ? t(agentCommands.loadingSkills ? 'acp.mentionLoading' : 'errors.conversation.skill-unavailable', { name: missingSkill }) : contextError}
            onRemoveQuote={(id) => {
              setComposerQuotes(quotes.filter((quote) => quote.id !== id));
              setContextError(null);
            }}
            onRemoveAttachment={removeComposerAttachment}
            onPreviewAttachment={openComposerAttachment}
            onRemoveWorkspaceFile={(id) => {
              setComposerWorkspaceFiles(
                workspaceFiles.filter((file) => file.id !== id),
              );
              setContextError(null);
            }}
            onOpenWorkspaceFile={openWorkspaceFile}
          />
          <SlashCommandMenu
            open={slashCommands.isOpen}
            groups={slashCommands.filteredGroups}
            activeIndex={slashCommands.activeIndex}
            onActiveIndexChange={slashCommands.setActiveIndex}
            onDismiss={slashCommands.dismiss}
            onSelect={(index) => { slashCommands.selectByIndex(index); }}
            variant="inline"
          >
            <div
              ref={inputScrollRef}
              className={CONVERSATION_HOME_COMPOSER_LAYOUT.inputScrollContainerClassName}
              style={resize.inputContainerStyle ?? undefined}
            >
              <ComposerLeadingAdornment
                committedSlashCommand={committedSlashCommand}
                remoteBinding={remoteBinding}
                disableRemoteUnbind={readOnly || busy || submittingAttachments}
                forgeBinding={composerDraft.draft.forge}
                slashAgentIconKey={slashAgentIconKey}
                adornmentRef={committedInputLayout.adornmentRef}
                onUnbindRemoteTask={handleUnbindRemoteTask}
                onUnbindForge={handleUnbindForge}
              />
              <PromptInputTextarea
                ref={composerTextareaRef}
                style={committedInputLayout.textareaStyle}
                className={CONVERSATION_HOME_COMPOSER_LAYOUT.textareaClassName}
                placeholder={readOnly ? t('demo.inputDisabled') : t(composerShortcutKey(slashCatalog), { lead: t('conversation.home.inputPlaceholder') })}
                onKeyDown={handleKeyDown}
                onPaste={(e) => { if (readOnly) e.preventDefault(); else void handlePaste(e); }}
                onDragEnter={dropZoneHandlers.onDragEnter}
                onDragOver={dropZoneHandlers.onDragOver}
                onDrop={(e) => { if (readOnly) e.preventDefault(); else dropZoneHandlers.onDrop(e); }}
                disabled={readOnly || busy || submittingAttachments}
              />
            </div>
          </SlashCommandMenu>
          <div
            data-slot="conversation-composer-toolbar"
            data-layout={isDirect ? 'configured' : 'simple'}
            className={`${CONVERSATION_HOME_COMPOSER_LAYOUT.toolbarClassName} ${isDirect ? CONVERSATION_HOME_COMPOSER_LAYOUT.configuredToolbarClassName : CONVERSATION_HOME_COMPOSER_LAYOUT.simpleToolbarClassName}`}
          >
            <div
              data-slot="conversation-composer-leading-actions"
              className={CONVERSATION_HOME_COMPOSER_LAYOUT.leadingActionsClassName}
            >
              <input
                ref={fileInputRef}
                type="file"
                multiple
                className="hidden"
                disabled={readOnly}
                onChange={readOnly ? undefined : handleFilesFromInput}
              />
              <ComposerAddMenu key={projectId} groups={slashCatalog} root={mentionRoot} onManage={onOpenComposerManagement} disabled={readOnly || busy || submittingAttachments}
                rolePickerRef={rolePicker} skillScope={agentCommands.catalogKey} hasSkillReferences={content.includes('〔✦')}
                textareaRef={composerTextareaRef} connection={connection} onConnectionSaved={connectionContext.onSaved}
                onChoose={item => slashCommands.selectCatalogItem(item, visibleContent)}
                onFile={entry => { if (projectId) addWorkspaceFile(composerWorkspaceFileRefFromEntry(projectId, entry), false); }} />
              <Button
                variant="ghost"
                size="icon"
                className="size-7 rounded-full"
                onClick={() => { void pickFiles(); }}
                disabled={readOnly || busy || submittingAttachments}
                aria-label={t('acp.attachHint')}
              >
                <Paperclip className="size-3.5" />
              </Button>
              {selectedRole && <ComposerRoleChip role={selectedRole} disabled={readOnly || busy || submittingAttachments}
                onReplace={() => rolePicker.current?.open()} onRemove={() => {
                  composerDraft.setRole(null);
                  composerTextareaRef.current?.focus();
                }} />}
            </div>
            <div
              data-slot="conversation-composer-trailing-actions"
              className={isDirect ? CONVERSATION_HOME_COMPOSER_LAYOUT.configuredTrailingActionsClassName : CONVERSATION_HOME_COMPOSER_LAYOUT.simpleTrailingActionsClassName}
            >
              {isDirect && !runModeRead && selectedDirectAgentObj ? (
                <>
                  <AcpModelThoughtSelects
                    models={directModels}
                    modelValue={selectedDirectModel}
                    unspecifiedModelLabel={modelFallback === 'provider-default' ? t('conversation.home.providerDefaultModel') : undefined}
                    agentType={selectedDirectAgentObj?.agentType}
                    launchGeneration={selectedDirectAgentObj?.launchGeneration}
                    configOptions={selectedDirectAgentObj?.configOptions}
                    modelBoundCatalogs={selectedDirectAgentObj?.modelBoundCatalogs}
                    configOptionValues={selectedDirectConfigOptions}
                    triggerClassName={CONVERSATION_HOME_COMPOSER_LAYOUT.configTriggerClassName}
                    onModelChange={(value) => {
                      const modelId = value ?? '';
                      const switched = switchAcpModelBoundOverrides({
                        remembered: selectedDirectModelBoundOverrides,
                        previousModelId: selectedDirectModel,
                        nextModelId: modelId,
                        currentOverrides: selectedDirectConfigOptions,
                        configOptions: selectedDirectAgentObj?.configOptions,
                        modelBoundCatalogs: selectedDirectAgentObj?.modelBoundCatalogs,
                      });
                      updateDirectConfig({
                        agentType: selectedDirectAgent,
                        modelId: modelId || undefined,
                        permissionMode: selectedDirectPermissionMode || undefined,
                        autoAccept: selectedDirectAutoAccept || undefined,
                        configOptions: switched.overrides,
                        modelBoundOverrides: switched.remembered,
                      });
                    }}
                    onConfigOptionChange={(optionId, value) => {
                      const next = updateAcpConfigOptionOverride(selectedDirectConfigOptions, optionId, value);
                      const remembered = rememberAcpModelBoundOverrides(
                        selectedDirectModelBoundOverrides,
                        selectedDirectModel,
                        next,
                      );
                      updateDirectConfig({
                        agentType: selectedDirectAgent,
                        modelId: selectedDirectModel || undefined,
                        permissionMode: selectedDirectPermissionMode || undefined,
                        autoAccept: selectedDirectAutoAccept || undefined,
                        configOptions: next,
                        modelBoundOverrides: remembered,
                      });
                    }}
                  />
                  <AcpSingleConfigMenu
                    label={t('acp.permissionMode')}
                    value={selectedDirectPermissionMode}
                    options={directPermissionModes}
                    unspecifiedLabel={t('workflowEditor.permissionModeUnspecified')}
                    align="end"
                    triggerClassName={CONVERSATION_HOME_COMPOSER_LAYOUT.configTriggerClassName}
                    autoAccept={selectedDirectAutoAccept}
                    autoAcceptLabel={t('acp.autoAccept')}
                    onAutoAcceptChange={(enabled) => updateDirectPermission({ autoAccept: enabled })}
                    onValueChange={(value) => updateDirectPermission({ permissionMode: value ?? null })}
                  />
                </>
              ) : null}
              {scheduledMode ? (
                <div className={`${CONVERSATION_HOME_COMPOSER_LAYOUT.submitActionsClassName} items-center gap-1`}>
                  <div className="flex min-w-0 overflow-hidden rounded-full bg-primary text-primary-foreground">
                    <Button size="sm" className="h-8 min-w-0 rounded-none px-3 shadow-none" disabled={!canCreateScheduledTask} onClick={() => void createScheduledTask()}><AlarmClock className="size-3.5" />{t('scheduled.composer.create')}</Button>
                    <DropdownMenu>
                      <DropdownMenuTrigger asChild><Button size="sm" className="h-8 w-6 rounded-none px-0 shadow-none" disabled={busy || submittingAttachments || !onCreateScheduledTask} aria-label={t('scheduled.composer.moreSendOptions')}><ChevronDown className="size-2.5" /></Button></DropdownMenuTrigger>
                      <DropdownMenuContent align="end">
                        <DropdownMenuItem onSelect={exitScheduledMode}>
                          <span className="text-xs leading-5 text-muted-foreground">{t('scheduled.composer.switchTo')}</span>
                          <Send className="size-3.5" />
                          <span>{t('acp.send')}</span>
                        </DropdownMenuItem>
                      </DropdownMenuContent>
                    </DropdownMenu>
                  </div>
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <Button variant="ghost" size="icon-sm" className="rounded-full" aria-label={t('scheduled.composer.configure')} onClick={openScheduledConfig}><Settings2 className="size-3.5" /></Button>
                    </TooltipTrigger>
                    <TooltipContent>{t('scheduled.composer.configure')}</TooltipContent>
                  </Tooltip>
                </div>
              ) : (
                <div className={`${CONVERSATION_HOME_COMPOSER_LAYOUT.submitActionsClassName} overflow-hidden rounded-full bg-primary text-primary-foreground`}>
                  <Button size="sm" className={`${CONVERSATION_HOME_COMPOSER_LAYOUT.sendButtonClassName} min-w-0 flex-1 rounded-none shadow-none`} disabled={!canSubmit} onClick={() => { void handleSubmit(); }}><Send className="size-3.5" />{t('acp.send')}</Button>
                  <DropdownMenu>
                    <DropdownMenuTrigger asChild><Button size="sm" className="h-8 w-6 rounded-none px-0 shadow-none" disabled={busy || submittingAttachments || !onCreateScheduledTask} aria-label={t('scheduled.composer.moreSendOptions')}><ChevronDown className="size-2.5" /></Button></DropdownMenuTrigger>
                    <DropdownMenuContent align="end">
                      <DropdownMenuItem onSelect={openScheduledConfig}>
                        <span className="text-xs leading-5 text-muted-foreground">{t('scheduled.composer.switchTo')}</span>
                        <AlarmClock className="size-3.5" />
                        <span>{t('scheduled.composer.create')}</span>
                      </DropdownMenuItem>
                    </DropdownMenuContent>
                  </DropdownMenu>
                </div>
              )}
            </div>
          </div>
        </PromptInput>
        </div>

        {/* File error */}
        {fileError ? (
          <div className="rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive">{fileError}</div>
        ) : null}

        {scheduledTaskCreated ? <ScheduledTaskCreatedNotice onOpenScheduledTasks={onOpenScheduledTasks} /> : null}

        {/* Run mode selector */}
        <div className={CONVERSATION_HOME_COMPOSER_LAYOUT.optionSectionClassName}>
          <span className="text-xs font-medium text-muted-foreground">{t('conversation.home.runMode')}</span>
          <Tabs value={runMode.mode} onValueChange={(value) => {
            if (value === 'direct') {
              onRunModeChange({ mode: 'direct' }, projectId);
            } else if (value === 'workflow') {
              onRunModeChange({ mode: 'workflow', workflowTemplateId: workflowTemplateId || runMode.workflowTemplateId, optionalEntryPreferences: runMode.optionalEntryPreferences }, projectId);
            } else {
              onRunModeChange({ mode: 'auto', autoConfig: autoConfigWithSession() }, projectId);
            }
          }}>
            <TabsList className={CONVERSATION_HOME_COMPOSER_LAYOUT.optionTabsListClassName}>
              {CONVERSATION_RUN_MODE_ORDER.map((mode) => (
                <TabsTrigger value={mode} disabled={Boolean(runModeRead) || (forgeDraft && mode !== 'direct')} className="px-3 text-xs" key={mode}>
                  {t(`conversation.home.${mode}`)}
                </TabsTrigger>
              ))}
            </TabsList>
          </Tabs>

          {showRunModeManagement ? (
            <Button variant="ghost" size="sm" className="ml-auto h-7 gap-1 text-xs" onClick={openRunModeSettings}>
              <Workflow className="size-3" />
              {t('conversation.home.configureNow')}
            </Button>
          ) : null}
        </div>

        {runModeRead === 'error' ? (
          <Button size="sm" variant="outline" onClick={onRetryRunMode}>{t('common.retry')}</Button>
        ) : runModeRead || (isDirect && !agentRegistry) ? (
          <span role="status" className="text-xs text-muted-foreground">{t('common.loading')}</span>
        ) : directIssue ? (
          <p role="alert" className="text-xs text-destructive">{directIssue}</p>
        ) : null}

        {isDirect ? (
          <div className={CONVERSATION_HOME_COMPOSER_LAYOUT.agentSectionClassName}>
            <span className="mr-1 text-xs font-medium text-muted-foreground">{t('conversation.home.selectAgent')}</span>
            <TooltipProvider>
              <Tabs value={selectedDirectAgent} onValueChange={selectDirectAgent} className={CONVERSATION_HOME_COMPOSER_LAYOUT.agentTabsClassName}>
                <TabsList variant="bare" className={CONVERSATION_HOME_COMPOSER_LAYOUT.agentTabsListClassName}>
                  {directAgentGroups.selectable.map(renderDirectAgentOption)}
                  {directAgentGroups.selectable.length > 0 && directAgentGroups.unavailable.length > 0 ? (
                    <span
                      aria-orientation="vertical"
                      className="mx-1 h-6 w-px shrink-0 bg-border/70"
                      role="separator"
                    />
                  ) : null}
                  {directAgentGroups.unavailable.map(renderDirectAgentOption)}
                </TabsList>
              </Tabs>
            </TooltipProvider>
            {agentRegistry && !runModeRead && agentOptions.length === 0 ? (
              <DirectAgentEmptyState onOpenAgentManagement={onOpenAgentManagement} />
            ) : null}
          </div>
        ) : isAuto ? (
          <div className={CONVERSATION_HOME_COMPOSER_LAYOUT.autoSectionClassName}>
            <div className="flex items-center gap-3">
              <Bot className="size-4 text-muted-foreground" />
              <div className="flex min-w-0 flex-1 flex-wrap items-center gap-3">
                {isDynamicAuto ? (
                  <div className={`${CONVERSATION_HOME_COMPOSER_LAYOUT.modeControlHeightClassName} flex min-w-0 items-center rounded-md border border-border/60 bg-background/40 px-3 text-xs text-muted-foreground`}>
                    <span className="truncate">{t('conversation.home.dynamicAgent')}</span>
                  </div>
                ) : (
                  <Select value={selectedAgent} onValueChange={(v) => { probeSelection(v); setSelectedAgent(v); setSelectedModel(''); setSelectedConfigOptions({}); setSelectedModelBoundOverrides({}); updateAutoSession({ agentType: v, modelId: undefined, configOptions: {}, modelBoundOverrides: {} }); }}>
                    <SelectTrigger className={`${CONVERSATION_HOME_COMPOSER_LAYOUT.modeControlHeightClassName} w-[180px] min-w-0 text-xs`}>
                      <SelectValue placeholder={t('conversation.home.selectAgent')} />
                    </SelectTrigger>
                    <SelectContent position="popper" align="start">
                      {agentOptions.map(({ agent: a, selectable, reason }) => (
                        <SelectItem key={a.agentType} value={a.agentType} disabled={!selectable} textValue={a.displayName}>
                          <span className="block min-w-0">
                            <AgentIdentityLabel iconKey={a.iconKey} name={a.displayName} />
                            {!selectable && reason ? <span className="mt-0.5 block whitespace-normal text-ui-caption text-destructive">{reason}</span> : null}
                          </span>
                        </SelectItem>
                      ))}
                      {agentOptions.length === 0 ? (
                        <div className="px-2 py-3 text-xs text-muted-foreground">{t('conversation.home.noAgent')}</div>
                      ) : null}
                    </SelectContent>
                  </Select>
                )}
                {!isDynamicAuto && selectedAgentObj ? (
                  <AcpModelThoughtSelects
                    models={models}
                    modelValue={selectedModel}
                    agentType={selectedAgentObj?.agentType}
                    launchGeneration={selectedAgentObj?.launchGeneration}
                    configOptions={selectedAgentObj?.configOptions}
                    modelBoundCatalogs={selectedAgentObj?.modelBoundCatalogs}
                    configOptionValues={selectedConfigOptions}
                    align="start"
                    triggerClassName={CONVERSATION_HOME_COMPOSER_LAYOUT.modeControlHeightClassName}
                    onModelChange={(value) => {
                      const modelId = value ?? '';
                      const switched = switchAcpModelBoundOverrides({
                        remembered: selectedModelBoundOverrides,
                        previousModelId: selectedModel,
                        nextModelId: modelId,
                        currentOverrides: selectedConfigOptions,
                        configOptions: selectedAgentObj?.configOptions,
                        modelBoundCatalogs: selectedAgentObj?.modelBoundCatalogs,
                      });
                      setSelectedModel(modelId);
                      setSelectedConfigOptions(switched.overrides);
                      setSelectedModelBoundOverrides(switched.remembered);
                      updateAutoSession({
                        modelId: modelId || undefined,
                        configOptions: switched.overrides,
                        modelBoundOverrides: switched.remembered,
                      });
                    }}
                    onConfigOptionChange={(optionId, value) => {
                      const next = updateAcpConfigOptionOverride(selectedConfigOptions, optionId, value);
                      const remembered = rememberAcpModelBoundOverrides(
                        selectedModelBoundOverrides,
                        selectedModel,
                        next,
                      );
                      setSelectedConfigOptions(next);
                      setSelectedModelBoundOverrides(remembered);
                      updateAutoSession({ configOptions: next, modelBoundOverrides: remembered });
                    }}
                  />
                ) : null}
                {!isDynamicAuto ? (
                  <AcpSingleConfigMenu
                    label={t('acp.permissionMode')}
                    value={selectedPermissionMode}
                    options={autoPermissionModes}
                    unspecifiedLabel={t('workflowEditor.permissionModeUnspecified')}
                    triggerClassName={CONVERSATION_HOME_COMPOSER_LAYOUT.modeControlHeightClassName}
                    autoAccept={selectedAutoAccept}
                    autoAcceptLabel={t('acp.autoAccept')}
                    onAutoAcceptChange={(enabled) => {
                      setSelectedAutoAccept(enabled);
                      updateAutoSession({ autoAccept: enabled || undefined });
                    }}
                    onValueChange={(value) => {
                      const next = value ?? '';
                      setSelectedPermissionMode(next);
                      updateAutoSession({ permissionMode: next || undefined });
                    }}
                  />
                ) : null}
                <Button variant="ghost" size="sm" className="h-7 gap-1 text-xs" onClick={openRunModeSettings}>
                  <Workflow className="size-3" />
                  {t('conversation.home.configureAuto')}
                </Button>
              </div>
            </div>
            <textarea
              className={CONVERSATION_HOME_COMPOSER_LAYOUT.autoGoalClassName}
              value={globalGoal}
              placeholder={t('runMode.globalGoalPlaceholder')}
              onChange={(event) => {
                const nextGlobalGoal = event.target.value;
                setGlobalGoal(nextGlobalGoal);
                updateAutoSession({ globalGoal: optionalRunModeText(nextGlobalGoal) });
              }}
            />
          </div>
        ) : (
          <div data-conversation-workflow-selector="true" className={CONVERSATION_HOME_COMPOSER_LAYOUT.workflowSectionClassName}>
            <Route className="size-4 text-muted-foreground" />
            <Select value={workflowTemplateId} onValueChange={(id) => { setWorkflowTemplateId(id); onRunModeChange({ mode: 'workflow', workflowTemplateId: id, optionalEntryPreferences: runMode.optionalEntryPreferences }, projectId); }}>
              <SelectTrigger className={`${CONVERSATION_HOME_COMPOSER_LAYOUT.modeControlHeightClassName} min-w-0 flex-1 text-xs`}>
                <SelectValue placeholder={t('conversation.home.selectWorkflowTemplate')} />
              </SelectTrigger>
              <SelectContent position="popper" align="start">
                {templates.map((tpl) => (
                  <SelectItem key={tpl.id} value={tpl.id}>{workflowTemplateDisplayName(tpl, t)}</SelectItem>
                ))}
                {templates.length === 0 ? (
                  <div className="px-2 py-3 text-xs text-muted-foreground">{t('conversation.home.noWorkflowTemplate')}</div>
                ) : null}
              </SelectContent>
            </Select>
            {showOptionalEntryToggle && selectedWorkflowTemplate?.optionalEntryStage ? (
              <label className="flex shrink-0 items-center gap-1.5">
                <span className="text-xs text-muted-foreground">{t(selectedWorkflowTemplate.optionalEntryStage.labelKey)}</span>
                <Switch
                  checked={includeOptionalEntry}
                  onCheckedChange={(checked) => onRunModeChange(setOptionalEntryPreference(runMode, selectedWorkflowTemplate.id, checked), projectId)}
                />
              </label>
            ) : null}
            <Button variant="ghost" size="sm" className="h-7 gap-1 text-xs" onClick={openRunModeSettings}>
              <Workflow className="size-3" />
              {t('conversation.home.configureWorkflow')}
            </Button>
          </div>
        )}
        {runModeError ? (
          <div className="flex items-start gap-3 whitespace-pre-wrap rounded-xl border border-destructive/30 bg-destructive/5 px-4 py-3 text-sm text-destructive">
            <span className="min-w-0 flex-1">{runModeError}</span>
            {showRunModeManagement ? (
              <Button variant="outline" size="sm" className="h-7 shrink-0 border-destructive/30 bg-background/40 px-2 text-xs text-destructive hover:text-destructive" onClick={openRunModeSettings}>
                <Workflow className="mr-1 size-3" />
                {t('conversation.runtime.repairAction')}
              </Button>
            ) : null}
          </div>
        ) : null}
      </div>
    </>
  );
}

export function DirectAgentEmptyState({
  onOpenAgentManagement,
}: {
  onOpenAgentManagement: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex min-w-0 items-center gap-2">
      <span className="truncate text-xs text-muted-foreground">{t('conversation.home.noAgent')}</span>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            type="button"
            variant="outline"
            size="icon"
            className="size-7 shrink-0 rounded-full border-border/60 bg-background/30"
            aria-label={t('agentManagement.addAgent')}
            onClick={onOpenAgentManagement}
          >
            <Plus className="size-3.5" />
          </Button>
        </TooltipTrigger>
        <TooltipContent>{t('agentManagement.addAgent')}</TooltipContent>
      </Tooltip>
    </div>
  );
}
