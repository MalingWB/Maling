import {
  AlarmClock, Bot, Braces, EyeOff, FileClock, FileCode2, FileDiff, FileText, FolderOpen, FolderTree,
  GitBranch, Globe, Hammer, Image, ListCollapse, Network, PanelRightClose, Paperclip, PencilLine,
  Settings2, SquareTerminal, TriangleAlert, Workflow, type LucideIcon,
} from 'lucide-react';

import { memo, type ReactNode, useLayoutEffect, useMemo, useRef } from 'react';
import { PanelRightOpen, X } from 'lucide-react';
import { WindowAction, WindowHeader } from './WorkspaceWindowActions';
import { isTauriRuntime } from '@/api/shared';
import { isPanelResource, useWorkspaceWindow, useWorkspaceOwnerRevision, workspaceWindowOwner } from '@/lib/workspace-detached';
import { Tooltip, TooltipTrigger, TooltipContent } from '@/components/ui/tooltip';
import { ErrorBoundary, type FallbackProps } from 'react-error-boundary';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';
import { RightWorkspaceFileMenu } from './RightWorkspaceFileMenu';
import { ContextMenuItem, ContextMenuSeparator } from '@/components/ui/context-menu';
import { isFileSurface, workspaceToolGroup } from './right-workspace-context';
import { useFileContentEntry } from './files/file-content-store';
import { useConversationBranchLiveSnapshot } from '@/lib/conversation-event-router';
import { AgentConversationPanel } from './AgentConversationPanel';
import { MAIN_WORKSPACE_TAB_ROOT, conversationDirectoryWorkspaceResourceKey, fileBrowserWorkspaceResourceKey, browserWorkspaceResourceKey, sourceControlWorkspaceResourceKey, useRightWorkspace, type RightWorkspaceResource } from './right-workspace-context';

/**
 * The rail selects a tool. File documents share a strip inside that tool;
 * only the active document mounts its content.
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
      {active && (isFileSurface(active) || workspaceToolGroup(active)) && <ResourceStrip active={active} />}
      {detachEntry && (active.kind !== 'terminal' || panelWindow.detached) ? (
        <WindowHeader title={active.title} icon={workspaceTabIcon(active)}>
          <WindowAction action={panelWindow.detached ? 'focus' : 'open'} busy={panelWindow.busy}
            onAction={panelWindow.detached ? panelWindow.focus : panelWindow.open} />
        </WindowHeader>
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
 * The run directory is conditional. Dynamic tools share one icon per group;
 * live Agent branches retain their individual attention subscriptions.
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
  const { tabs, activeTabKey, previewKeys, toolKeys, activateTab, closeWorkspace } = useRightWorkspace();
  const options = useWorkspaceEntryOptions();
  const ToggleIcon = expanded ? PanelRightClose : PanelRightOpen;
  const iconClass = 'workspace-rail-icon relative grid size-9 shrink-0 place-items-center rounded-xl text-muted-foreground hover:bg-sidebar-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring';
  const files = tabs.filter(isFileSurface);
  const previews = files.filter(tab => tab.kind !== 'file-browser');
  useWorkspaceOwnerRevision();
  const localFiles = files.filter(tab => !workspaceWindowOwner(tab));
  const candidates = localFiles.length ? localFiles : files;
  const fileRanks = new Map(previewKeys?.map((key, index) => [key, index]));
  const fileRank = (tab: RightWorkspaceResource) => tab.key === activeTabKey ? -1 : fileRanks.get(tab.key) ?? Infinity;
  const selectedFile = candidates.length ? candidates.reduce((best, tab) => fileRank(tab) < fileRank(best) ? tab : best) : undefined;
  const groups = new Map<string, RightWorkspaceResource[]>();
  const ranks = new Map(toolKeys?.map((key, index) => [key, index]));
  for (const tab of tabs) {
    if (isFileSurface(tab) || options.some(option => option.key === tab.key)) continue;
    const id = workspaceToolGroup(tab) ?? `resource:${tab.key}`;
    const members = groups.get(id);
    if (members) members.push(tab);
    else groups.set(id, [tab]);
  }
  const rank = (tab: RightWorkspaceResource) => tab.key === activeTabKey ? -1 : ranks.get(tab.key) ?? Infinity;
  const selectTab = (key: string) => {
    if (expanded && activeTabKey === key) void closeWorkspace();
    else void activateTab(key);
  };

  return (
    <div
      className="flex h-full min-h-0 shrink-0 flex-col items-center bg-sidebar pb-1.5"
      style={{ width: RIGHT_WORKSPACE_ICON_RAIL_WIDTH }}
      aria-label={t('workspace.rightWorkspace')}
      data-right-workspace-icon-rail="true"
      data-state={expanded ? 'open' : 'closed'}
      data-theme-role="sidebar"
    >
      <div className="flex min-h-0 w-full flex-1 flex-col items-center gap-1 overflow-y-auto py-1.5 [scrollbar-width:none]">
      {options.map((option) => {
        const Icon = resourceIcons[option.id];
        const folder = option.id === 'file-browser';
        const target = folder ? selectedFile : tabs.find(tab => tab.key === option.key);
        const count = folder ? previews.length : 0;
        const button = <TooltipTrigger asChild>
          <button type="button" className={iconClass}
            onClick={() => target ? selectTab(target.key) : option.open()}
            aria-label={option.label} aria-pressed={!!target && activeTabKey === target.key && expanded}
            data-right-workspace-rail-option={option.id} data-file-key={folder ? target?.key : undefined}
            data-right-workspace-rail-preview={count || undefined}>
            <RailAttentionDot shown={folder && files.some(item => item.attention)}><Icon className="size-4" aria-hidden="true" /></RailAttentionDot>
            {count > 1 && <span aria-hidden="true" className="absolute bottom-0 right-0 rounded-full bg-card px-1 text-[10px] leading-3 text-card-foreground">{count > 99 ? '99+' : count}</span>}
          </button>
        </TooltipTrigger>;
        return (
          <Tooltip key={option.id}>
            {target && ((folder && count > 0) || (option.id === 'browser' && !workspaceWindowOwner(target))) ? (
              <RightWorkspaceFileMenu key={JSON.stringify([target.scopeKey, target.key])} tab={target}
                switchItems={folder && files.length > 1 ? <PreviewChoices tabs={files} selected={target.key} /> : null}>{button}</RightWorkspaceFileMenu>
            ) : button}
            <TooltipContent side="left" className="max-w-72 break-words">{option.description}{folder && files.length > 1 ? ` · ${t('workspace.switchPreview')}` : ''}</TooltipContent>
          </Tooltip>
        );
      })}
      {Array.from(groups, ([id, members]) => {
        const tab = members.reduce((best, item) => rank(item) < rank(best) ? item : best);
        const active = activeTabKey === tab.key;
        const label = tab.title;
        const Icon = resourceIcons[tab.kind === 'workflow-edit' || tab.kind === 'auto-config' ? 'workflow-view' : tab.kind];
        return (
          <Tooltip key={id}>
            <RightWorkspaceFileMenu key={JSON.stringify([tab.scopeKey, tab.key])} tab={tab} switchItems={members.length > 1 ? <PreviewChoices tabs={members} selected={tab.key} /> : null}>
              <TooltipTrigger asChild>
                <button
                  type="button"
                  className={iconClass}
                  onClick={() => selectTab(tab.key)}
                  aria-label={label}
                  aria-haspopup="menu"
                  aria-pressed={active && expanded}
                  data-right-workspace-rail-dynamic={tab.key}
                >
                  {tab.kind === 'agent-transcript' ? <AgentIcon tab={tab} /> : (
                    <RailAttentionDot shown={members.some(item => item.attention)}><Icon className="size-4" aria-hidden="true" /></RailAttentionDot>
                  )}
                  {members.length > 1 && <span aria-hidden="true" className="absolute bottom-0 right-0 rounded-full bg-card px-1 text-[10px] leading-3 text-card-foreground">{members.length > 99 ? '99+' : members.length}</span>}
                </button>
              </TooltipTrigger>
            </RightWorkspaceFileMenu>
            <TooltipContent side="left" className="max-w-72 break-words">{label}</TooltipContent>
          </Tooltip>
        );
      })}
      </div>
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
              <ToggleIcon className="size-4" aria-hidden="true" />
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

function ResourceStrip({ active }: { active: RightWorkspaceResource }) {
  const { tabs, activateTab, closeTab } = useRightWorkspace();
  const tree = useWorkspaceEntryOptions().find(option => option.id === 'file-browser');
  const group = workspaceToolGroup(active);
  const documents = tabs.filter(tab => group ? workspaceToolGroup(tab) === group : isFileSurface(tab) && tab.kind !== 'file-browser');
  const selected = useRef<HTMLButtonElement>(null);
  const { t } = useTranslation();
  useLayoutEffect(() => { selected.current?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' }); }, [active.key]);
  if (group ? documents.length < 2 : !tree || !documents.length) return null;
  const browsing = active.kind === 'file-browser';
  return <nav className="flex min-w-0 shrink-0 items-center gap-1 border-b px-2 py-1" aria-label={group ? active.title : tree?.label}>
    {!group && tree && <Button size="sm" variant={browsing ? 'secondary' : 'ghost'} className="h-7 shrink-0 text-xs" data-document-tree aria-pressed={browsing}
      onClick={() => tabs.some(item => item.key === tree.key) ? void activateTab(tree.key) : tree.open()}>
      <FolderOpen className="size-3.5" />{tree.label}
    </Button>}
    <div className="flex min-w-0 flex-1 gap-1 overflow-x-auto [scrollbar-width:thin]">
      {documents.map((tab, index) => {
        const current = active.key === tab.key;
        const detail = tab.kind === 'conversation-asset' ? tab.path ?? tab.description : tab.description;
        const label = 'gitSource' in tab ? `Git · ${tab.title}` : group ? `${index + 1} · ${tab.title}` : tab.title;
        return <RightWorkspaceFileMenu key={tab.key} tab={tab}>
          <div className={cn('flex shrink-0 items-center rounded-md', current && 'bg-accent text-accent-foreground')}>
            <Tooltip><TooltipTrigger asChild>
              <button type="button" ref={current ? selected : undefined} data-document-key={group ? undefined : tab.key} data-tool-key={group ? tab.key : undefined} aria-pressed={current}
                className="flex h-7 max-w-44 items-center gap-1 rounded-md px-2 text-xs hover:bg-accent" onClick={() => void activateTab(tab.key)}>
                <ResourceIcon tab={tab} /><span className="truncate">{label}</span>
              </button>
            </TooltipTrigger><TooltipContent className="max-w-72 break-all">{label}{detail && detail !== tab.title ? ` · ${detail}` : ''}</TooltipContent></Tooltip>
            <Tooltip><TooltipTrigger asChild><Button size="icon" variant="ghost" className="size-6" aria-label={`${t('common.close')} ${label}`} onClick={() => void closeTab(tab.key)}><X className="size-3" /></Button></TooltipTrigger><TooltipContent>{t('common.close')}</TooltipContent></Tooltip>
          </div>
        </RightWorkspaceFileMenu>;
      })}
    </div>
  </nav>;
}

function PreviewChoices({ tabs, selected }: { tabs: RightWorkspaceResource[]; selected: string }) {
  const { activateTab } = useRightWorkspace();
  return <>
    <ContextMenuSeparator />
    {tabs.map((tab, index) => {
      const detail = tab.kind === 'conversation-asset' ? tab.path ?? tab.description : tab.description;
      return <ContextMenuItem key={tab.key} data-preview-select={tab.key} aria-current={tab.key === selected}
        className="max-w-72 text-xs aria-current:bg-accent" onSelect={() => void activateTab(tab.key)}>
        <span className="shrink-0 text-muted-foreground">{index + 1}</span>
        {workspaceTabIcon(tab)}
        <span className="min-w-0 truncate">{tab.title}
          {detail && detail !== tab.title && <span dir="ltr" className="block truncate text-[11px] text-muted-foreground">{detail}</span>}
        </span>
      </ContextMenuItem>;
    })}
  </>;
}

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

const resourceIcons = {
  'file-browser': FolderOpen, 'source-control': GitBranch, browser: Globe, terminal: SquareTerminal,
  'conversation-directory': FolderTree, 'agent-transcript': Bot,
  'workflow-view': Workflow, 'workflow-edit': PencilLine, 'auto-config': Settings2,
  'mermaid-diagram': Network, 'scheduled-task-config': AlarmClock, 'forge-preview': Hammer,
  'system-prompt': FileCode2, 'hidden-prompt-section': EyeOff, 'compaction-summary': ListCollapse,
  'raw-frames': Braces, 'draft-attachment': Paperclip, 'turn-attachment': Paperclip,
  file: FileText, 'file-version': FileClock, 'file-diff': FileDiff, 'conversation-asset': FileText, 'acp-image': Image,
} satisfies Record<RightWorkspaceResource['kind'], LucideIcon>;

function workspaceTabIcon(tab: RightWorkspaceResource) {
  const Icon = resourceIcons[tab.kind];
  return <Icon className="size-3.5 shrink-0" aria-hidden="true" />;
}
