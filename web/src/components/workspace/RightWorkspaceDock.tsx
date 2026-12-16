import { AlarmClock, Bot, Braces, FileCode2, FileDiff, FileText, FolderOpen, GitBranch, Globe, Hammer, PanelRightClose, PencilLine, Settings2, SquareTerminal, TriangleAlert, Workflow } from 'lucide-react';

import { memo, type ReactNode, useMemo } from 'react';
import { ExternalLink, LoaderCircle, X } from 'lucide-react';
import { isTauriRuntime } from '@/api/shared';
import { isPanelResource, useWorkspaceWindow } from '@/lib/workspace-detached';
import { Tooltip, TooltipTrigger, TooltipContent } from '@/components/ui/tooltip';
import { ErrorBoundary, type FallbackProps } from 'react-error-boundary';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';
import { RightWorkspaceFileMenu } from './RightWorkspaceFileMenu';
import { useFileContentEntry } from './files/file-content-store';
import { useConversationBranchLiveSnapshot } from '@/lib/conversation-event-router';
import { AgentConversationPanel } from './AgentConversationPanel';
import { MAIN_WORKSPACE_TAB_ROOT, conversationDirectoryWorkspaceResourceKey, fileBrowserWorkspaceResourceKey, browserWorkspaceResourceKey, sourceControlWorkspaceResourceKey, useRightWorkspace, type RightWorkspaceResource } from './right-workspace-context';

/**
 * The drawer renders only the active resource. Tabs stay an internal store
 * concern (dedupe, LRU, scope restore) — all navigation and closing happens
 * through the persistent icon rail, so no tab strip is mounted.
 */
export const RightWorkspaceDock = memo(function RightWorkspaceDock({
  acpChatEventPageSize,
  acpChatEventWindowPageCount,
}: {
  acpChatEventPageSize?: number;
  acpChatEventWindowPageCount?: number;
}) {
  const { t } = useTranslation();
  const { tabs, activeTabKey, renderResource } = useRightWorkspace();
  const active = tabs.find((tab) => tab.key === activeTabKey) ?? null;
  const panelWindow = useWorkspaceWindow(active);
  const detachEntry = isTauriRuntime() && isPanelResource(active);

  return (
    <section
      className="flex h-full min-h-0 min-w-0 flex-col bg-card text-card-foreground"
      aria-label={t('workspace.rightWorkspace')}
      data-right-workspace-active-source-control-path={active?.kind === 'source-control' ? active.root.workspacePath ?? 'main' : undefined}
      data-right-workspace-dock="true"
      data-theme-role="panel"
    >
      {detachEntry ? (
        <div className="flex h-9 shrink-0 items-center justify-end border-b border-border/60 bg-muted/10 px-1">
          <Tooltip><TooltipTrigger asChild><Button variant="ghost" size="icon" className="size-8 shrink-0"
            aria-label={t(panelWindow.detached ? 'workspace.windows.focus' : 'workspace.windows.open')}
            disabled={panelWindow.busy}
            onClick={() => void (panelWindow.detached ? panelWindow.focus() : panelWindow.open())}>
            {panelWindow.busy ? <LoaderCircle className="size-4 animate-spin" /> : <ExternalLink className="size-4" />}
          </Button></TooltipTrigger><TooltipContent>{t(panelWindow.detached ? 'workspace.windows.focus' : 'workspace.windows.open')}</TooltipContent></Tooltip>
        </div>
      ) : null}
      <div className="flex min-h-0 flex-1 flex-col">
        <ErrorBoundary FallbackComponent={RightWorkspacePanelFallback} resetKeys={[active?.key]}>
          {active?.kind === 'agent-transcript' ? (
            <AgentConversationPanel
              key={active.key}
              resource={active}
              eventPageSize={acpChatEventPageSize}
              eventWindowPageCount={acpChatEventWindowPageCount}
            />
          ) : null}
          {panelWindow.error ? <p role="alert" className="px-3 text-xs text-destructive">{t('workspace.windows.failed')}</p> : null}
          {active && active.kind !== 'agent-transcript' ? (
            panelWindow.detached
              ? <div className="flex flex-1 items-center justify-center"><Button variant="outline" size="sm" disabled={panelWindow.busy} onClick={() => void panelWindow.focus()}>
                  {t(panelWindow.busy ? 'workspace.windows.busy' : 'workspace.windows.focus')}
                </Button></div>
              : <div className="flex min-h-0 flex-1 flex-col" inert={panelWindow.busy}>{renderResource(active)}</div>
          ) : null}
          {!active ? (
            <div className="flex min-h-0 flex-1 items-center justify-center p-3 text-xs text-muted-foreground" data-right-workspace-empty="true">
              {t('workspace.emptyDock')}
            </div>
          ) : null}
        </ErrorBoundary>
      </div>
    </section>
  );
});

function RightWorkspacePanelFallback({ resetErrorBoundary }: FallbackProps) {
  const { t } = useTranslation();
  return (
    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 p-6 text-center" role="alert" data-right-workspace-panel-error="true">
      <TriangleAlert className="size-5 text-destructive" aria-hidden="true" />
      <p className="text-sm text-muted-foreground">{t('workspace.panelFailed')}</p>
      <Button type="button" variant="outline" size="sm" className="h-7 text-xs" onClick={resetErrorBoundary}>{t('common.retry')}</Button>
    </div>
  );
}

type WorkspaceEntryOption = {
  key: string;
  id: 'file-browser' | 'source-control' | 'conversation-directory' | 'browser' | 'terminal';
  label: string;
  description: string;
  icon: typeof FolderOpen;
  open: () => void;
};

/** Fixed width of the persistent vertical icon rail (px). */
export const RIGHT_WORKSPACE_ICON_RAIL_WIDTH = 48;

function useWorkspaceEntryOptions(): WorkspaceEntryOption[] {
  const { t } = useTranslation();
  const { conversationDirectoryEntry, openResource, projectId, scopeKey } = useRightWorkspace();
  return useMemo<WorkspaceEntryOption[]>(() => {
    if (!projectId || !scopeKey) return [];
    const entries: WorkspaceEntryOption[] = [{
      id: 'file-browser',
      key: fileBrowserWorkspaceResourceKey(projectId),
      label: t('workspace.files'),
      description: t('workspace.browseWorkspaceFiles'),
      icon: FolderOpen,
      open: () => {
        void openResource({
          kind: 'file-browser',
          key: fileBrowserWorkspaceResourceKey(projectId),
          scopeKey,
          projectId,
          // The provider projects both roots onto the current session.
          root: MAIN_WORKSPACE_TAB_ROOT,
          browseMain: false,
          title: t('workspace.files'),
          description: t('workspace.browseWorkspaceFiles'),
          attention: false,
        });
      },
    }, {
      id: 'source-control',
      key: sourceControlWorkspaceResourceKey(projectId),
      label: t('sourceControl.title'),
      description: t('sourceControl.description'),
      icon: GitBranch,
      open: () => {
        void openResource({
          kind: 'source-control',
          key: sourceControlWorkspaceResourceKey(projectId),
          scopeKey,
          projectId,
          root: MAIN_WORKSPACE_TAB_ROOT,
          browseMain: false,
          title: t('sourceControl.title'),
          description: t('sourceControl.description'),
          attention: false,
        });
      },
    }, {
      id: 'browser',
      key: browserWorkspaceResourceKey(),
      label: t('workspace.browser.title'),
      description: t('workspace.browser.description'),
      icon: Globe,
      open: () => {
        void openResource({
          kind: 'browser',
          key: browserWorkspaceResourceKey(),
          scopeKey,
          title: t('workspace.browser.title'),
          description: t('workspace.browser.description'),
          attention: false,
        });
      },
    }, {
      id: 'terminal',
      key: 'terminal',
      label: t('terminal.panelTitle'),
      description: t('terminal.panelDescription'),
      icon: SquareTerminal,
      open: () => {
        void openResource({
          kind: 'terminal',
          key: 'terminal',
          scopeKey,
          title: t('terminal.panelTitle'),
          description: t('terminal.panelDescription'),
          attention: false,
        });
      },
    }];
    if (conversationDirectoryEntry) {
      entries.push({
        id: 'conversation-directory',
        key: conversationDirectoryWorkspaceResourceKey(conversationDirectoryEntry.locator),
        label: t('workspace.runDirectory'),
        description: t('workspace.browseRunDirectory'),
        icon: FileText,
        open: () => {
          void openResource({
            ...conversationDirectoryEntry,
            key: conversationDirectoryWorkspaceResourceKey(conversationDirectoryEntry.locator),
          });
        },
      });
    }
    return entries;
  }, [conversationDirectoryEntry, openResource, projectId, scopeKey, t]);
}

/**
 * Persistent vertical icon rail: every workspace feature stays visible as an
 * icon at all times, so switching features never requires re-opening a menu.
 * Fixed entries (files, source control, browser, terminal, run directory) are
 * always shown; transient resources without a fixed entry (agent transcripts,
 * workflow views, files, diffs...) appear as dynamic icons while open.
 * Clicking an icon opens or focuses its resource; clicking the icon of the
 * visible resource collapses the drawer without releasing any resources.
 * The rail has a fixed width and never resizes — dragging only affects the
 * drawer content area.
 */
export const RightWorkspaceIconRail = memo(function RightWorkspaceIconRail({
  expanded,
  onToggleExpanded,
}: {
  expanded: boolean;
  onToggleExpanded?: () => void;
}) {
  const { t } = useTranslation();
  const { tabs, activeTabKey, activateTab, closeTab, closeWorkspace } = useRightWorkspace();
  const options = useWorkspaceEntryOptions();
  const activeResource = expanded ? tabs.find(tab => tab.key === activeTabKey) : undefined;
  const closeLabel = `${t('common.close')} ${activeResource?.title ?? ''}`;
  const iconClass = 'workspace-rail-icon relative grid size-9 shrink-0 place-items-center rounded-xl text-muted-foreground hover:bg-sidebar-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring';
  const dynamicTabs = tabs.filter(tab => !options.some(option => option.key === tab.key));
  const selectTab = (key: string) => {
    if (expanded && activeTabKey === key) void closeWorkspace();
    else void activateTab(key);
  };

  return (
    <div
      className="flex h-full min-h-0 shrink-0 flex-col items-center gap-1 overflow-y-auto bg-sidebar py-3 [scrollbar-width:none]"
      style={{ width: RIGHT_WORKSPACE_ICON_RAIL_WIDTH }}
      aria-label={t('workspace.rightWorkspace')}
      data-right-workspace-icon-rail="true"
      data-state={expanded ? 'open' : 'closed'}
      data-theme-role="sidebar"
    >
      {options.map((option) => {
        const Icon = option.icon;
        const active = activeTabKey === option.key;
        return (
          <Tooltip key={option.id}>
            <TooltipTrigger asChild>
              <button
                type="button"
                className={iconClass}
                onClick={() => tabs.some(tab => tab.key === option.key) ? selectTab(option.key) : option.open()}
                aria-label={option.label}
                aria-pressed={active && expanded}
                data-right-workspace-rail-option={option.id}
              >
                <Icon className="size-4" aria-hidden="true" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="left">{option.description}</TooltipContent>
          </Tooltip>
        );
      })}
      {dynamicTabs.map((tab) => {
        const active = activeTabKey === tab.key;
        return (
          <Tooltip key={tab.key}>
            <RightWorkspaceFileMenu tab={tab}>
              <TooltipTrigger asChild>
                <button
                  type="button"
                  className={iconClass}
                  onClick={() => selectTab(tab.key)}
                  aria-label={tab.title}
                  aria-pressed={active && expanded}
                  data-right-workspace-rail-dynamic={tab.key}
                >
                  <ResourceIcon tab={tab} />
                </button>
              </TooltipTrigger>
            </RightWorkspaceFileMenu>
            <TooltipContent side="left">{tab.title}</TooltipContent>
          </Tooltip>
        );
      })}
      <div className="mt-auto" />
      {activeResource && (
        <Tooltip>
          <TooltipTrigger asChild>
            <Button variant="ghost" size="icon" className="size-9 shrink-0 text-muted-foreground"
              data-right-workspace-rail-close="true" aria-label={closeLabel}
              onClick={() => void closeTab(activeResource.key)}>
              <X className="size-4" />
            </Button>
          </TooltipTrigger>
          <TooltipContent side="left">{closeLabel}</TooltipContent>
        </Tooltip>
      )}
      {onToggleExpanded ? (
        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              className={cn(
                'grid size-9 shrink-0 place-items-center rounded-lg text-muted-foreground transition-colors hover:bg-sidebar-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
                expanded && 'bg-sidebar-accent text-foreground',
              )}
              onClick={onToggleExpanded}
              aria-label={expanded ? t('workspace.closeWorkspace') : t('workspace.openWorkspace')}
              aria-pressed={expanded}
              data-right-workspace-rail-toggle="true"
            >
              <PanelRightClose className="size-4" aria-hidden="true" />
            </button>
          </TooltipTrigger>
          <TooltipContent side="left">
            {expanded ? t('workspace.closeWorkspace') : t('workspace.openWorkspace')}
          </TooltipContent>
        </Tooltip>
      ) : null}
    </div>
  );
});

function ResourceIcon({ tab }: { tab: RightWorkspaceResource }) {
  if (tab.kind === 'agent-transcript') return <AgentIcon tab={tab} />;
  if (tab.kind === 'file') return <FileIcon tab={tab} />;
  return <RailAttentionDot shown={tab.attention}>{workspaceTabIcon(tab)}</RailAttentionDot>;
}

function AgentIcon({ tab }: { tab: Extract<RightWorkspaceResource, { kind: 'agent-transcript' }> }) {
  const live = useConversationBranchLiveSnapshot(tab.locator, tab.locator.branchId);
  return <RailAttentionDot shown={live.revision > 0 ? live.attention : tab.attention}>{workspaceTabIcon(tab)}</RailAttentionDot>;
}

function FileIcon({ tab }: { tab: Extract<RightWorkspaceResource, { kind: 'file' }> }) {
  const entry = useFileContentEntry(tab.key);
  const failed = entry.status === 'error' || entry.saveState.kind === 'error' || entry.saveState.kind === 'conflict';
  return <RailAttentionDot shown={tab.attention || failed}>{workspaceTabIcon(tab)}</RailAttentionDot>;
}

function RailAttentionDot({ shown, children }: { shown: boolean; children: ReactNode }) {
  if (!shown) return <>{children}</>;
  return (
    <span className="relative">
      {children}
      <span data-rail-attention="true" className="absolute -right-0.5 -top-0.5 size-1.5 rounded-full bg-amber-500" aria-hidden="true" />
    </span>
  );
}

function workspaceTabIcon(tab: RightWorkspaceResource) {
  return tab.kind === 'agent-transcript'
    ? <Bot className="size-3.5 shrink-0" />
    : tab.kind === 'workflow-view'
    ? <GitBranch className="size-3.5 shrink-0" />
    : tab.kind === 'workflow-edit'
      ? <PencilLine className="size-3.5 shrink-0" />
      : tab.kind === 'auto-config'
        ? <Settings2 className="size-3.5 shrink-0" />
      : tab.kind === 'hidden-prompt-section' || tab.kind === 'compaction-summary'
        ? <FileText className="size-3.5 shrink-0" />
      : tab.kind === 'system-prompt'
        ? <FileCode2 className="size-3.5 shrink-0" />
        : tab.kind === 'scheduled-task-config'
          ? <AlarmClock className="size-3.5 shrink-0" />
          : tab.kind === 'forge-preview'
            ? <Hammer className="size-3.5 shrink-0" />
          : tab.kind === 'raw-frames'
          ? <Braces className="size-3.5 shrink-0" />
          : tab.kind === 'source-control'
            ? <GitBranch className="size-3.5 shrink-0" />
          : tab.kind === 'file-browser'
            ? <FolderOpen className="size-3.5 shrink-0" />
            : tab.kind === 'browser'
              ? <Globe className="size-3.5 shrink-0" />
            : tab.kind === 'file-diff'
              ? <FileDiff className="size-3.5 shrink-0" />
            : tab.kind === 'mermaid-diagram'
              ? <Workflow className="size-3.5 shrink-0" />
            : tab.kind === 'terminal'
              ? <SquareTerminal className="size-3.5 shrink-0" />
              : <FileText className="size-3.5 shrink-0" />;
}
