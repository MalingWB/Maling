/** @vitest-environment jsdom */

import React, { act, useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@/lib/conversation-event-router', async () => {
  const actual = await vi.importActual<typeof import('@/lib/conversation-event-router')>('@/lib/conversation-event-router');
  return {
    ...actual,
    useConversationBranchLiveSnapshot: () => ({ revision: 1, contentRevision: 1, status: null, attention: true }),
  };
});

vi.mock('@/components/workspace/AgentConversationPanel', () => ({
  AgentConversationPanel: ({ resource }: { resource: { locator: { branchId: string } } }) => (
    <div data-conversation-viewport="true" data-rendered-agent-branch={resource.locator.branchId} />
  ),
}));

import { ACPMessageList, buildAcpTimelineProjection } from '@/components/acp/ACPChatDialog';
import { AvatarPreferencesProvider } from '@/components/avatar/AvatarPreferencesContext';
import { RightWorkspaceDock, RightWorkspaceIconRail } from '@/components/workspace/RightWorkspaceDock';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
  agentTranscriptResourceKey,
  useRightWorkspaceCommands,
  createDraftAttachmentWorkspaceResource,
  conversationDirectoryWorkspaceResourceKey,
  ConversationWorkspaceStore,
  createConversationWorkspaceScope,
  createDraftConversationWorkspaceScope,
  RightWorkspaceProvider,
  sourceControlWorkspaceResourceKey,
  useRightWorkspace,
  type AgentTranscriptLocator,
} from '@/components/workspace/right-workspace-context';
import type { AcpSessionVm, AcpUiEventVm } from '@/types';
import { createDefaultAvatarPreferences } from '@/lib/avatar';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

class ControlledResizeObserver {
  static instances: ControlledResizeObserver[] = [];
  private readonly callback: ResizeObserverCallback;
  disconnected = false;

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback;
    ControlledResizeObserver.instances.push(this);
  }

  observe() {}
  unobserve() {}
  disconnect() { this.disconnected = true; }

  flush(target: Element) {
    this.callback([{ target } as ResizeObserverEntry], this as unknown as ResizeObserver);
  }
}

const locator = (branchId: string): AgentTranscriptLocator => ({
  projectId: 'project-1',
  taskId: 'task-1',
  taskUuid: 'task-uuid-1',
  runId: 'run-1',
  roundId: 'round-1',
  nodeId: 'node-1',
  attemptId: 'attempt-1',
  branchId,
});

function resource(branchId: string) {
  const branchLocator = locator(branchId);
  return {
    kind: 'agent-transcript' as const,
    key: agentTranscriptResourceKey(branchLocator),
    scopeKey: 'draft:default',
    title: branchId,
    status: 'running',
    attention: false,
    locator: branchLocator,
  };
}

function SeedTabs({ branches }: { branches: string[] }) {
  const workspace = useRightWorkspace();
  useEffect(() => {
    for (const branch of branches) workspace.openResource(resource(branch));
  }, [branches, workspace.openResource]);
  return null;
}

function OpenEmptyWorkspace() {
  const workspace = useRightWorkspace();
  useEffect(() => workspace.openWorkspace(), [workspace.openWorkspace]);
  return null;
}

function ConversationDirectoryEntry({ attemptId = 'attempt-1' }: { attemptId?: string }) {
  const workspace = useRightWorkspace();
  useEffect(() => {
    if (!workspace.scopeKey) return;
    workspace.setConversationDirectoryEntry({
      kind: 'conversation-directory',
      scopeKey: workspace.scopeKey,
      title: '运行目录',
      description: 'running',
      attention: false,
      locator: {
        projectId: 'project-1',
        taskId: 'task-1',
        runId: 'run-1',
        roundId: 'round-1',
        nodeId: 'node-1',
        attemptId,
      },
    });
    return () => workspace.setConversationDirectoryEntry(null);
  }, [attemptId, workspace.scopeKey, workspace.setConversationDirectoryEntry]);
  return null;
}

function SeedWorkflowResource({ guarded = false }: { guarded?: boolean }) {
  const workspace = useRightWorkspace();
  useEffect(() => {
    const resource = {
      kind: 'workflow-view' as const,
      key: 'workflow-view:project-1:task-1:run-1',
      scopeKey: 'draft:default',
      title: 'Workflow',
      attention: false,
      locator: { projectId: 'project-1', taskId: 'task-1', runId: 'run-1' },
    };
    workspace.openResource(resource);
    const unregisterRenderer = workspace.registerResourceRenderer('workflow-view', (active) => (
      <div data-rendered-resource={active.kind}>{active.title}</div>
    ));
    const unregisterGuard = guarded
      ? workspace.registerResourceCloseResolver('workflow-view', () => false)
      : () => {};
    return () => {
      unregisterGuard();
      unregisterRenderer();
    };
  }, [guarded, workspace.openResource, workspace.registerResourceCloseResolver, workspace.registerResourceRenderer]);
  return null;
}

function WorkspaceProbe() {
  const workspace = useRightWorkspace();
  const runDirectory = workspace.tabs.find((tab) => tab.kind === 'conversation-directory');
  const sourceControl = workspace.tabs.find((tab) => tab.kind === 'source-control');
  const sourceControlPaths = workspace.tabs.flatMap((tab) => (
    tab.kind === 'source-control' ? [tab.root.workspacePath ?? ''] : []
  ));
  return (
    <output
      data-workspace-tab-count={workspace.tabs.length}
      data-workspace-active-tab={workspace.activeTabKey ?? ''}
      data-workspace-width={workspace.width}
      data-workspace-open={workspace.requestedOpen}
      data-workspace-open-revision={workspace.openRevision}
      data-workspace-run-directory-attempt={runDirectory?.kind === 'conversation-directory' ? runDirectory.locator.attemptId : ''}
      data-workspace-source-control-path={sourceControl?.kind === 'source-control' ? sourceControl.root.workspacePath ?? '' : ''}
      data-workspace-source-control-paths={sourceControlPaths.join(',')}
    >
      {workspace.tabs.map((tab) => tab.kind === 'agent-transcript' ? tab.locator.branchId : tab.key).join(',')}
    </output>
  );
}

function TransitionGuardProbe({ resolve }: { resolve: ReturnType<typeof vi.fn> }) {
  const workspace = useRightWorkspace();
  const makeResource = (key: string) => ({
    kind: 'workflow-view' as const,
    key,
    scopeKey: 'draft:default',
    title: key,
    attention: false,
    locator: { projectId: 'default', taskId: key, runId: 'run-1' },
  });
  useEffect(() => workspace.registerResourceCloseResolver('workflow-view', resolve), [resolve, workspace.registerResourceCloseResolver]);
  useEffect(() => {
    void workspace.openResource(makeResource('first'));
  }, [workspace.openResource]);
  return <button type="button" data-open-second onClick={() => void workspace.openResource(makeResource('second'))}>open second</button>;
}

beforeEach(() => {
  ControlledResizeObserver.instances = [];
  vi.stubGlobal('ResizeObserver', ControlledResizeObserver);
});

afterEach(() => {
  document.body.replaceChildren();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

async function closeRailResource(container: HTMLElement) {
  const icon = container.querySelector<HTMLElement>('[data-right-workspace-rail-dynamic][aria-pressed="true"], [data-file-key][aria-pressed="true"]')!;
  await act(async () => { icon.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2 })); });
  await act(async () => document.querySelector<HTMLElement>('[data-resource-close]')!.click());
}

function LifecycleRail() {
  const w = useRightWorkspace();
  return <><RightWorkspaceIconRail expanded={w.requestedOpen} onToggleExpanded={() => w.requestedOpen ? void w.closeWorkspace() : w.openWorkspace()} />
    {w.requestedOpen && <RightWorkspaceDock />}<WorkspaceProbe /></>;
}

describe('right workspace DOM lifecycle', () => {
  it('keeps a newer terminal selection across collapse and rejects callbacks from a replaced panel', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    let w!: ReturnType<typeof useRightWorkspace>;
    function Probe() { w = useRightWorkspace(); return null; }
    const terminal = { kind: 'terminal', key: 'terminal', scopeKey: 'draft:default', title: 'Terminal', attention: false,
      selection: { scopeKey: 'local', sessionId: 'returned' } } as const;
    try {
      await act(async () => root.render(<RightWorkspaceProvider><Probe /></RightWorkspaceProvider>));
      await act(async () => w.openResource(terminal));
      const previous = w.tabs[0];
      await act(async () => w.rememberTerminalSelection(previous, 'local', 'newer'));
      await act(async () => w.rememberTerminalSelection(previous, 'local', 'late'));
      await act(async () => w.closeWorkspace());
      await act(async () => w.openWorkspace());
      expect(w.tabs[0]).toMatchObject({ selection: { scopeKey: 'local', sessionId: 'newer' } });
    } finally { await act(async () => root.unmount()); host.remove(); }
  });

  it('guards sent attachment aliases and rejects a changed alias after an async confirmation', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    let w!: ReturnType<typeof useRightWorkspace>;
    let commands!: ReturnType<typeof useRightWorkspaceCommands>;
    function Probe() { w = useRightWorkspace(); commands = useRightWorkspaceCommands(); return <LifecycleRail />; }
    const scopeKey = 'draft:default';
    const draft = createDraftAttachmentWorkspaceResource({ scopeKey, projectId: 'default',
      attachment: { id: 'one', name: 'preview.png', size: 128, mime: 'image/png', source: 'paste' } });
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider><Probe /></RightWorkspaceProvider></TooltipProvider>));
      await act(async () => w.openResource(draft));
      expect(commands.aliasOpenDraftAttachment('one', 'sent')).toBe(true);
      await act(async () => w.openResource({ scopeKey, kind: 'workflow-edit', key: 'edit', mode: 'edit', title: 'Edit',
        attention: false, locator: { projectId: 'default', taskId: 't', runId: 'r' } }));
      const release = w.registerResourceCloseResolver('workflow-edit', () => false);
      await act(async () => { expect(commands.activatePreviewAlias('sent')).toBe(true); });
      expect(w.activeTabKey).toBe('edit');
      release();
      let confirm!: (allow: boolean) => void;
      const pending = new Promise<boolean>(resolve => { confirm = resolve; });
      const unregister = w.registerResourceCloseResolver('workflow-edit', () => pending);
      await act(async () => { commands.activatePreviewAlias('sent'); });
      expect(commands.aliasOpenDraftAttachment('one', 'replacement')).toBe(true);
      await act(async () => confirm(true));
      expect(w.activeTabKey).toBe('edit');
      unregister();
      await act(async () => { commands.activatePreviewAlias('replacement'); });
      expect(w.activeTabKey).toBe(draft.key);
    } finally { await act(async () => root.unmount()); host.remove(); }
  });

  it('dismisses stale group menus on selection changes', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    let w!: ReturnType<typeof useRightWorkspace>;
    function Probe() { w = useRightWorkspace(); return <LifecycleRail />; }
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider><Probe /></RightWorkspaceProvider></TooltipProvider>));
      for (const key of ['a', 'b']) await act(async () => w.openResource({ scopeKey: 'draft:default', kind: 'mermaid-diagram', key, title: 'Diagram', source: key, attention: false }));
      const icon = host.querySelector<HTMLElement>('[data-right-workspace-rail-dynamic="b"]')!;
      await act(async () => { icon.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2 })); });
      expect(document.querySelector('[data-resource-close="b"]')).not.toBeNull();
      await act(async () => w.activateTab('a'));
      expect(document.querySelector('[data-resource-close]')).toBeNull();
    } finally { await act(async () => root.unmount()); host.remove(); }
  });

  it('separates Git from Auto workflow and restores guarded views within one tool', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    let w!: ReturnType<typeof useRightWorkspace>;
    function Probe() { w = useRightWorkspace(); return <LifecycleRail />; }
    const base = { scopeKey: 'draft:default', attention: false, locator: { projectId: 'default', taskId: 't', runId: 'r' } };
    const rail = () => [...host.querySelectorAll<HTMLButtonElement>('[data-right-workspace-rail-dynamic]')];
    const switchTo = (key: string) => act(async () => host.querySelector<HTMLElement>(`[data-tool-key="${key}"]`)!.click());
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider><Probe /></RightWorkspaceProvider></TooltipProvider>));
      await act(async () => w.openResource({ ...base, kind: 'workflow-view', key: 'view', title: 'View' }));
      expect.soft(host.querySelectorAll('.lucide-git-branch')).toHaveLength(1);
      await act(async () => w.openResource({ ...base, kind: 'auto-config', key: 'config', title: 'Auto' }));
      await act(async () => w.openResource({ ...base, kind: 'workflow-edit', mode: 'edit', key: 'edit', title: 'Edit' }));
      expect(rail()).toHaveLength(1);
      expect(rail()[0].querySelector('.lucide-workflow')).not.toBeNull();
      const release = w.registerResourceCloseResolver('workflow-edit', () => false);
      await switchTo('view');
      await closeRailResource(host);
      expect(w.activeTabKey).toBe('edit');
      release();
      await switchTo('view');
      for (const key of ['a', 'b']) await act(async () => w.openResource({ ...base, kind: 'mermaid-diagram', key, title: 'Diagram', source: key }));
      expect(rail()).toHaveLength(2);
      expect(rail()[1].querySelector('.lucide-network')).not.toBeNull();
      await act(async () => rail()[0].click());
      expect(w.activeTabKey).toBe('view');
      await closeRailResource(host);
      expect(w.activeTabKey).toBe('edit');
      await closeRailResource(host);
      expect(w.activeTabKey).toBe('config');
      await closeRailResource(host);
      expect(rail()).toHaveLength(1);
    } finally { await act(async () => root.unmount()); host.remove(); }
  });

  it('keeps previews reachable from a detached tree and offers browser release', async () => {
    const windows = await import('@/lib/workspace-detached');
    const owner = vi.spyOn(windows, 'workspaceWindowOwner');
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    let w!: ReturnType<typeof useRightWorkspace>;
    function Probe() { w = useRightWorkspace(); return <LifecycleRail />; }
    const icon = (id: string) => host.querySelector<HTMLElement>(`[data-right-workspace-rail-option="${id}"]`)!;
    const menu = async (id: string) => act(async () => { icon(id).dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2 })); });
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider><Probe /></RightWorkspaceProvider></TooltipProvider>));
      await act(async () => w.openResource({ scopeKey: 'draft:default', attention: false, title: 'a', key: 'git', kind: 'file-diff', projectId: 'default', gitSource: { kind: 'workspace', workspacePath: null, path: 'a', area: 'unstaged' } }));
      await act(async () => host.querySelector<HTMLElement>('[data-document-tree]')!.click());
      await menu('file-browser');
      expect.soft(document.querySelector('[data-preview-select="git"]')).not.toBeNull();
      await act(async () => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
      owner.mockImplementation(tab => tab?.kind === 'file-browser' ? 'detached' : null);
      await act(async () => icon('terminal').click());
      expect.soft(icon('file-browser').dataset.fileKey).toBe('git');
      await act(async () => icon('browser').click());
      await menu('browser');
      const close = document.querySelector<HTMLElement>('[data-resource-close]');
      expect(close).not.toBeNull();
      await act(async () => close!.click());
      expect(w.tabs.some(tab => tab.kind === 'browser')).toBe(false);
    } finally { owner.mockRestore(); await act(async () => root.unmount()); host.remove(); }
  });

  it('shares the folder across conversation files and Git without merging their identities', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    let w!: ReturnType<typeof useRightWorkspace>;
    function Probe() { w = useRightWorkspace(); return <LifecycleRail />; }
    const base = { scopeKey: 'draft:default', title: 'report.md', attention: false };
    const turn = { ...base, locator: locator('main'), changeSetId: 'set', changeId: 'one' };
    const icon = () => host.querySelector<HTMLElement>('[data-right-workspace-rail-preview]')!;
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider><Probe /></RightWorkspaceProvider></TooltipProvider>));
      await act(async () => w.openResource({ ...turn, key: 'one', kind: 'file-version' }));
      await act(async () => w.openResource({ ...turn, key: 'two', kind: 'file-diff', changeId: 'two' }));
      await act(async () => w.openResource({ ...turn, key: 'three', kind: 'turn-attachment', attachmentId: 'three' }));
      expect(host.querySelectorAll('[data-right-workspace-rail-dynamic]')).toHaveLength(0);
      expect(icon().dataset.fileKey).toBe('three');
      const chooseFirst = async () => {
        await act(async () => { icon().dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2 })); });
        await act(async () => document.querySelector<HTMLElement>('[data-preview-select="one"]')!.click());
      };
      const guard = vi.fn().mockResolvedValue(false);
      const unregister = w.registerResourceCloseResolver('turn-attachment', guard);
      await chooseFirst();
      expect(w.activeTabKey).toBe('three');
      await closeRailResource(host);
      expect(guard).toHaveBeenLastCalledWith(expect.objectContaining({ key: 'three' }), 'close');
      expect(w.tabs).toHaveLength(3);
      unregister();
      await chooseFirst();
      expect(w.activeTabKey).toBe('one');
      await act(async () => w.openResource({ ...base, key: 'git', kind: 'file-diff', projectId: 'default', gitSource: { kind: 'workspace', workspacePath: null, path: 'report.md', area: 'unstaged' } }));
      expect(icon().dataset.rightWorkspaceRailOption).toBe('file-browser');
      expect(host.querySelectorAll('[data-right-workspace-rail-dynamic]')).toHaveLength(0);
      expect(host.querySelectorAll('[data-document-key]')).toHaveLength(4);
      await act(async () => host.querySelector<HTMLElement>('[data-document-key="one"]')!.click());
      expect(w.activeTabKey).toBe('one');
      await act(async () => icon().click());
      expect(w.requestedOpen).toBe(false);
      await act(async () => icon().click());
      await closeRailResource(host);
      expect(w.activeTabKey).toBe('git');
      expect(w.tabs.map(tab => tab.key)).not.toContain('one');
      await act(async () => host.querySelector<HTMLElement>('[data-document-tree]')!.click());
      expect(w.tabs.find(tab => tab.key === w.activeTabKey)?.kind).toBe('file-browser');
      expect(icon().getAttribute('aria-pressed')).toBe('true');
    } finally { await act(async () => root.unmount()); }
  });
  it.each(['browser', 'dynamic', 'last'])('preserves presentation and close semantics: %s', async kind => {
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    const resolve = vi.fn().mockResolvedValue(true);
    const click = (attr: string) => act(async () => container.querySelector<HTMLButtonElement>(`[data-right-workspace-rail-${attr}]`)!.click());
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider>
        {kind === 'dynamic' && <TransitionGuardProbe resolve={resolve} />}<LifecycleRail />
      </RightWorkspaceProvider></TooltipProvider>));
      const selector = kind === 'dynamic' ? 'dynamic' : 'option="browser"';
      if (kind !== 'dynamic') await click(selector);
      if (kind !== 'last') {
        await click('toggle');
        await click(selector);
        expect(container.querySelector('output')?.dataset.workspaceTabCount).toBe('1');
        expect(container.querySelector('output')?.dataset.workspaceOpen).toBe('true');
        expect(resolve).not.toHaveBeenCalledWith(expect.anything(), 'close');
      }
      if (kind === 'browser') {
        await click('option="terminal"');
        await click(selector);
      }
      const before = container.querySelector('output')!.dataset;
      const retained = { workspaceActiveTab: before.workspaceActiveTab, workspaceTabCount: before.workspaceTabCount };
      await click(selector);
      expect(container.querySelector('output')?.dataset).toMatchObject({ ...retained, workspaceOpen: 'false' });
      expect(container.querySelector('[data-right-workspace-icon-rail] [aria-pressed="true"]')).toBeNull();
      await click(selector);
      expect(container.querySelector('output')?.dataset).toMatchObject({ ...retained, workspaceOpen: 'true' });
      if (kind === 'dynamic') {
        expect(resolve).toHaveBeenCalledWith(expect.anything(), 'workspace-close');
        resolve.mockResolvedValueOnce(false);
        await click(selector);
        expect(resolve).toHaveBeenLastCalledWith(expect.anything(), 'workspace-close');
        expect(container.querySelector('output')?.dataset).toMatchObject({ ...retained, workspaceOpen: 'true' });
      }
    } finally { await act(async () => root.unmount()); }
  });
  it('ignores a delayed open after the user collapses the drawer', async () => {
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    let release!: (allowed: boolean) => void;
    const pending = new Promise<boolean>(done => { release = done; });
    const resolve = vi.fn((_, reason) => reason === 'deactivate' ? pending : Promise.resolve(true));
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider>
        <TransitionGuardProbe resolve={resolve} /><LifecycleRail />
      </RightWorkspaceProvider></TooltipProvider>));
      const click = (selector: string) => act(async () => container.querySelector<HTMLButtonElement>(selector)!.click());
      await click('[data-open-second]');
      expect(resolve).toHaveBeenCalledWith(expect.anything(), 'deactivate');
      await click('[data-right-workspace-rail-dynamic]');
      await act(async () => release(true));
      expect(container.querySelector('output')?.dataset.workspaceOpen).toBe('false');
    } finally { await act(async () => root.unmount()); }
  });
  it.each(['switch', 'reopen'])('ignores a delayed collapse after a newer %s', async action => {
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    let release!: (allowed: boolean) => void;
    const pending = new Promise<boolean>(done => { release = done; });
    const resolve = vi.fn((_, reason) => reason === 'workspace-close' ? pending : Promise.resolve(true));
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider>
        <TransitionGuardProbe resolve={resolve} /><LifecycleRail />
      </RightWorkspaceProvider></TooltipProvider>));
      const click = (selector: string) => act(async () => container.querySelector<HTMLButtonElement>(selector)!.click());
      await click('[data-right-workspace-rail-dynamic]');
      expect(resolve).toHaveBeenCalledWith(expect.anything(), 'workspace-close');
      await click('[data-open-second]');
      if (action === 'reopen') await click('[data-right-workspace-rail-dynamic="first"]');
      await act(async () => release(true));
      expect(container.querySelector('output')?.dataset).toMatchObject({
        workspaceActiveTab: action === 'switch' ? 'second' : 'first', workspaceOpen: 'true', workspaceTabCount: '2',
      });
    } finally { await act(async () => root.unmount()); }
  });

  it('honors transition guards and reports deactivation separately from actual close', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const resolve = vi.fn().mockResolvedValue(false);
    try {
      await act(async () => {
        root.render(
          <RightWorkspaceProvider>
            <TransitionGuardProbe resolve={resolve} />
            <WorkspaceProbe />
          </RightWorkspaceProvider>,
        );
      });
      await act(async () => container.querySelector<HTMLButtonElement>('[data-open-second]')?.click());
      expect(resolve).toHaveBeenCalledWith(expect.objectContaining({ key: 'first' }), 'deactivate');
      expect(container.querySelector('output')?.getAttribute('data-workspace-tab-count')).toBe('1');
      expect(container.querySelector('output')?.getAttribute('data-workspace-active-tab')).toBe('first');

      resolve.mockResolvedValue(true);
      await act(async () => container.querySelector<HTMLButtonElement>('[data-open-second]')?.click());
      expect(container.querySelector('output')?.getAttribute('data-workspace-tab-count')).toBe('2');
      expect(container.querySelector('output')?.getAttribute('data-workspace-active-tab')).toBe('second');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('restores the active conversation snapshot without rendering another scope tabs', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const store = new ConversationWorkspaceStore();
    const first = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
    const second = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-2', taskUuid: 'task-uuid-2', runId: 'run-1' });
    store.save(first, {
      tabs: [{ ...resource('agent-a'), scopeKey: first.key }],
      activeTabKey: resource('agent-a').key,
    });
    store.save(second, {
      tabs: [{ ...resource('agent-b'), scopeKey: second.key }],
      activeTabKey: resource('agent-b').key,
    });
    store.openWorkspace(first, { explicit: true });
    try {
      await act(async () => {
        root.render(<RightWorkspaceProvider scope={first} store={store}><WorkspaceProbe /></RightWorkspaceProvider>);
      });
      expect(container.querySelector('output')?.textContent).toBe('agent-a');
      expect(container.querySelector('output')?.dataset.workspaceOpen).toBe('true');
      await act(async () => {
        root.render(<RightWorkspaceProvider scope={second} store={store}><WorkspaceProbe /></RightWorkspaceProvider>);
      });
      expect(container.querySelector('output')?.textContent).toBe('agent-b');
      expect(container.querySelector('output')?.dataset.workspaceOpen).toBe('false');

      store.openWorkspace(second, { explicit: true });
      store.closeWorkspace(first);
      await act(async () => {
        root.render(<RightWorkspaceProvider scope={first} store={store}><WorkspaceProbe /></RightWorkspaceProvider>);
      });
      expect(container.querySelector('output')?.dataset.workspaceOpen).toBe('false');
      await act(async () => {
        root.render(<RightWorkspaceProvider scope={second} store={store}><WorkspaceProbe /></RightWorkspaceProvider>);
      });
      expect(container.querySelector('output')?.dataset.workspaceOpen).toBe('true');
      await act(async () => {
        root.render(<RightWorkspaceProvider scope={first} store={store}><WorkspaceProbe /></RightWorkspaceProvider>);
      });
      expect(container.querySelector('output')?.textContent).toBe('agent-a');
      expect(container.querySelector('output')?.dataset.workspaceOpen).toBe('false');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('keeps the rendered tab in place when the conversation scope refines its identity', async () => {
    // deep link 进入会话页时 task uuid 先未知、后补齐：scope 键变化是身份细化，
    // 已渲染的 Tab（如自动打开的铸造预览）必须留在原处，不能被卸载重建。
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const store = new ConversationWorkspaceStore();
    const pending = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', runId: 'run-1' });
    const resolved = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
    const preview = {
      kind: 'forge-preview' as const,
      taskUuid: 'task-uuid-1',
      key: 'forge-preview:project-1:task-1:task-uuid-1',
      scopeKey: pending.key,
      title: 'Forge preview',
      attention: false,
      projectId: 'project-1',
      taskId: 'task-1',
    };
    store.save(pending, { tabs: [preview], activeTabKey: preview.key });
    store.openWorkspace(pending, { explicit: true });

    function PreviewHost() {
      const workspace = useRightWorkspace();
      useEffect(() => workspace.registerResourceRenderer('forge-preview', (active) => (
        <output key={active.key} data-preview-scope={active.scopeKey}>{active.key}</output>
      )), [workspace.registerResourceRenderer]);
      return <>{workspace.tabs.map((tab) => workspace.renderResource(tab))}</>;
    }

    try {
      await act(async () => {
        root.render(<RightWorkspaceProvider scope={pending} store={store}><PreviewHost /></RightWorkspaceProvider>);
      });
      const before = container.querySelector('output');
      expect(before?.textContent).toBe('forge-preview:project-1:task-1:task-uuid-1');
      expect(before?.dataset.previewScope).toBe(pending.key);

      await act(async () => {
        root.render(<RightWorkspaceProvider scope={resolved} store={store}><PreviewHost /></RightWorkspaceProvider>);
      });
      const after = container.querySelector('output');
      // 同一个 DOM 节点原地更新：Tab 的组件实例与交互状态都还在。
      expect(after).toBe(before);
      expect(after?.dataset.previewScope).toBe(resolved.key);
      expect(store.has(pending)).toBe(false);
      expect(store.peekShellState(resolved).requestedOpen).toBe(true);
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });

  it('restores shell presentation and promotes draft content into the created conversation', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const store = new ConversationWorkspaceStore();
    const draft = createDraftConversationWorkspaceScope('project-1');
    const conversation = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', runId: 'run-1' });

    function OpenDraftWorkspace() {
      const workspace = useRightWorkspace();
      useEffect(() => {
        void workspace.openResource({ ...resource('draft-agent'), scopeKey: draft.key });
        workspace.setWidth(684);
      }, [workspace.openResource, workspace.setWidth]);
      return null;
    }

    try {
      await act(async () => {
        root.render(
          <RightWorkspaceProvider scope={draft} store={store} initialWidth={440}>
            <OpenDraftWorkspace />
            <WorkspaceProbe />
          </RightWorkspaceProvider>,
        );
      });
      expect(container.querySelector('output')?.dataset).toMatchObject({
        workspaceOpen: 'true',
        workspaceWidth: '684',
        workspaceTabCount: '1',
      });

      await act(async () => root.render(<div data-run-mode="true" />));
      expect(container.querySelector('[data-run-mode="true"]')).not.toBeNull();

      await act(async () => {
        root.render(
          <RightWorkspaceProvider scope={draft} store={store} initialWidth={440}>
            <WorkspaceProbe />
          </RightWorkspaceProvider>,
        );
      });
      expect(container.querySelector('output')?.dataset).toMatchObject({
        workspaceOpen: 'true',
        workspaceWidth: '684',
        workspaceTabCount: '1',
      });

      store.promoteDraft(draft, conversation);

      await act(async () => {
        root.render(
          <RightWorkspaceProvider scope={conversation} store={store} initialWidth={440}>
            <WorkspaceProbe />
          </RightWorkspaceProvider>,
        );
      });
      expect(container.querySelector('output')?.dataset).toMatchObject({
        workspaceOpen: 'true',
        workspaceWidth: '684',
        workspaceTabCount: '1',
      });
      expect(container.querySelector('output')?.textContent).toBe('draft-agent');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('rejects a resource descriptor owned by another conversation scope', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const scope = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', runId: 'run-1' });
    try {
      await act(async () => {
        root.render(
          <RightWorkspaceProvider scope={scope}>
            <SeedTabs branches={['agent-from-default-draft']} />
            <WorkspaceProbe />
          </RightWorkspaceProvider>,
        );
      });
      expect(container.querySelector('output')?.getAttribute('data-workspace-tab-count')).toBe('0');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('renders a blank entry surface when the workspace is open without resources', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <RightWorkspaceProvider>
            <OpenEmptyWorkspace />
            <RightWorkspaceDock />
          </RightWorkspaceProvider>,
        );
      });
      expect(container.querySelector('[data-right-workspace-empty="true"]')).not.toBeNull();
      expect(container.querySelector('[data-right-workspace-empty="true"]')?.textContent).toContain('图标栏');
      expect(container.querySelector('[data-right-workspace-tab-strip="true"]')).toBeNull();
      expect(container.querySelector('[data-right-workspace-empty-option]')).toBeNull();
      expect(container.querySelector('[data-right-workspace-new-tab-menu]')).toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('offers the current conversation run directory from both workspace entry surfaces', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const scope = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', runId: 'run-1' });
    const expectedKey = conversationDirectoryWorkspaceResourceKey({
      projectId: 'project-1', taskId: 'task-1', runId: 'run-1', roundId: 'round-1', nodeId: 'node-1', attemptId: 'attempt-1',
    });
    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <RightWorkspaceProvider scope={scope}>
              <OpenEmptyWorkspace />
              <ConversationDirectoryEntry />
              <RightWorkspaceDock />
              <RightWorkspaceIconRail expanded={false} />
              <WorkspaceProbe />
            </RightWorkspaceProvider>
          </TooltipProvider>,
        );
      });
      const railOption = container.querySelector<HTMLButtonElement>('[data-right-workspace-rail-option="conversation-directory"]');
      expect(railOption).not.toBeNull();
      await act(async () => railOption?.click());
      expect(container.querySelector('output')?.getAttribute('data-workspace-active-tab')).toBe(expectedKey);

      await act(async () => {
        root.render(
          <TooltipProvider>
            <RightWorkspaceProvider scope={scope}>
              <OpenEmptyWorkspace />
              <ConversationDirectoryEntry attemptId="attempt-2" />
              <RightWorkspaceDock />
              <RightWorkspaceIconRail expanded={false} />
              <WorkspaceProbe />
            </RightWorkspaceProvider>
          </TooltipProvider>,
        );
      });
      const probe = container.querySelector('output');
      expect(probe?.getAttribute('data-workspace-tab-count')).toBe('1');
      expect(probe?.getAttribute('data-workspace-active-tab')).toBe(expectedKey);
      expect(probe?.getAttribute('data-workspace-run-directory-attempt')).toBe('attempt-2');

    } finally {
      await act(async () => root.unmount());
    }
  });

  it.each([false, true])('distinguishes workflow view from source control on the rail (expanded=%s)', async expanded => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const locator = { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'r' };
    const scope = createConversationWorkspaceScope(locator);
    function OpenWorkflow() {
      const { openResource } = useRightWorkspace();
      useEffect(() => { void openResource({ kind: 'workflow-view', key: 'view', scopeKey: scope.key, title: '查看工作流', attention: false, locator }); }, [openResource]);
      return null;
    }
    try {
      await act(async () => root.render(<TooltipProvider><RightWorkspaceProvider scope={scope}>
        <OpenWorkflow /><RightWorkspaceIconRail expanded={expanded} />
      </RightWorkspaceProvider></TooltipProvider>));
      expect(container.querySelector('[data-right-workspace-rail-option="source-control"] .lucide-git-branch')).not.toBeNull();
      expect(container.querySelector('[data-right-workspace-rail-dynamic="view"] .lucide-eye')).not.toBeNull();
    } finally { await act(async () => root.unmount()); }
  });

  it('keeps one source-control tab while following the current workspace identity', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const scope = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', runId: 'run-1' });
    const firstPath = 'D:/repo/.gold-band/worktrees/worker-a';
    const secondPath = 'D:/repo/.gold-band/worktrees/worker-b';
    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <RightWorkspaceProvider scope={scope} workLocation={{ kind: 'worktree', path: firstPath, branch: null }}>
              <OpenEmptyWorkspace />
              <RightWorkspaceDock />
              <RightWorkspaceIconRail expanded={false} />
              <WorkspaceProbe />
            </RightWorkspaceProvider>
          </TooltipProvider>,
        );
      });
      const railOption = container.querySelector<HTMLButtonElement>('[data-right-workspace-rail-option="source-control"]');
      expect(railOption).not.toBeNull();
      await act(async () => railOption?.click());
      expect(container.querySelector('output')?.dataset).toMatchObject({
        workspaceActiveTab: sourceControlWorkspaceResourceKey('project-1'),
        workspaceSourceControlPath: firstPath,
      });
      expect(container.querySelector('[data-right-workspace-dock="true"]')?.getAttribute('data-right-workspace-active-source-control-path'))
        .toBe(firstPath);

      await act(async () => {
        root.render(
          <TooltipProvider>
            <RightWorkspaceProvider scope={scope} workLocation={{ kind: 'worktree', path: secondPath, branch: null }}>
              <OpenEmptyWorkspace />
              <RightWorkspaceDock />
              <RightWorkspaceIconRail expanded />
              <WorkspaceProbe />
            </RightWorkspaceProvider>
          </TooltipProvider>,
        );
      });
      expect(container.querySelector('output')?.dataset).toMatchObject({
        workspaceTabCount: '1',
        workspaceActiveTab: sourceControlWorkspaceResourceKey('project-1'),
        workspaceSourceControlPath: secondPath,
      });
      expect(container.querySelector('[data-right-workspace-dock="true"]')?.getAttribute('data-right-workspace-active-source-control-path'))
        .toBe(secondPath);
      const railAgain = container.querySelector<HTMLButtonElement>('[data-right-workspace-rail-option="source-control"]');
      await act(async () => railAgain?.click());
      expect(container.querySelector('output')?.dataset).toMatchObject({
        workspaceTabCount: '1', workspaceOpen: 'false',
        workspaceActiveTab: sourceControlWorkspaceResourceKey('project-1'),
        workspaceSourceControlPath: secondPath,
      });
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('renders only the active locator resource through the conversation host and honors its close guard', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <RightWorkspaceProvider>
            <SeedWorkflowResource guarded />
            <TooltipProvider><LifecycleRail /></TooltipProvider>
          </RightWorkspaceProvider>,
        );
      });
      expect(container.querySelector('[data-rendered-resource="workflow-view"]')?.textContent).toBe('Workflow');
      expect(container.querySelector('[data-right-workspace-rail-close]')).toBeNull();
      await closeRailResource(container);
      expect(container.querySelector('output')?.getAttribute('data-workspace-tab-count')).toBe('1');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('hydrates the persisted width after the asynchronous sidebar VM arrives', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(<RightWorkspaceProvider initialWidth={440}><WorkspaceProbe /></RightWorkspaceProvider>);
      });
      expect(container.querySelector('output')?.getAttribute('data-workspace-width')).toBe('440');
      await act(async () => {
        root.render(<RightWorkspaceProvider initialWidth={612}><WorkspaceProbe /></RightWorkspaceProvider>);
      });
      expect(container.querySelector('output')?.getAttribute('data-workspace-width')).toBe('612');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('navigates concurrent transient resources through dynamic rail icons without a tab strip', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <RightWorkspaceProvider>
              <SeedTabs branches={['agent-a', 'agent-b']} />
              <LifecycleRail />
            </RightWorkspaceProvider>
          </TooltipProvider>,
        );
      });
      // No tab strip is mounted at all: navigation lives on the rail.
      expect(container.querySelector('[data-right-workspace-tab-strip="true"]')).toBeNull();
      expect(container.querySelector('[data-right-workspace-overflow-menu="true"]')).toBeNull();
      const dynamicIcons = container.querySelectorAll<HTMLElement>('[data-right-workspace-rail-dynamic]');
      expect(dynamicIcons).toHaveLength(2);
      expect(dynamicIcons[0].querySelector('[data-rail-attention]')).not.toBeNull();
      const iconFor = (branchId: string) => container.querySelector<HTMLElement>(`[data-right-workspace-rail-dynamic="${agentTranscriptResourceKey(locator(branchId))}"]`);
      expect(iconFor('agent-b')?.getAttribute('aria-pressed')).toBe('true');

      // Switching resources happens by clicking the dynamic rail icons.
      await act(async () => iconFor('agent-a')?.click());
      expect(container.querySelector('[data-rendered-agent-branch="agent-a"]')).not.toBeNull();
      expect(container.querySelector('[data-rendered-agent-branch="agent-b"]')).toBeNull();
      expect(iconFor('agent-a')?.getAttribute('aria-pressed')).toBe('true');

      await act(async () => iconFor('agent-a')!.click());
      expect(container.querySelector('[data-right-workspace-dock]')).toBeNull();
      expect(container.querySelectorAll('[data-right-workspace-rail-dynamic]')).toHaveLength(2);
      await act(async () => iconFor('agent-a')!.click());
      expect(container.querySelector('[data-rendered-agent-branch="agent-a"]')).not.toBeNull();
      const toggle = () => container.querySelector<HTMLButtonElement>('[data-right-workspace-rail-toggle]')!.click();
      await act(async () => toggle());
      expect(container.querySelector('[data-right-workspace-dock]')).toBeNull();
      await act(async () => toggle());
      expect(container.querySelector('[data-rendered-agent-branch="agent-a"]')).not.toBeNull();
      expect(container.querySelectorAll('[data-right-workspace-rail-dynamic]')).toHaveLength(2);
      const closeActive = () => closeRailResource(container);
      await closeActive();
      expect(container.querySelectorAll('[data-right-workspace-rail-dynamic]')).toHaveLength(1);
      expect(container.querySelector('[data-rendered-agent-branch="agent-b"]')).not.toBeNull();
      // Closing the last open resource empties the drawer.
      await closeActive();
      expect(container.querySelectorAll('[data-right-workspace-rail-dynamic]')).toHaveLength(0);
      expect(container.querySelector('[data-right-workspace-empty="true"]')).not.toBeNull();
      await act(async () => root.unmount());
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('opens the same resource choices from the fixed icon rail and focuses the resulting Tab', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <RightWorkspaceProvider>
              <SeedTabs branches={['agent-a']} />
              <RightWorkspaceDock />
              <RightWorkspaceIconRail expanded={false} />
              <WorkspaceProbe />
            </RightWorkspaceProvider>
          </TooltipProvider>,
        );
      });
      const railOption = container.querySelector<HTMLButtonElement>('[data-right-workspace-rail-option="file-browser"]');
      expect(railOption).not.toBeNull();
      expect(container.querySelector('[data-right-workspace-new-tab-menu]')).toBeNull();

      await act(async () => railOption?.click());

      const probe = container.querySelector('output');
      expect(probe?.getAttribute('data-workspace-tab-count')).toBe('2');
      expect(probe?.getAttribute('data-workspace-active-tab')).toBe('file-browser:default');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('mounts a ConversationViewport only for the active Tab', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const branches = ['agent-a', 'agent-b'];
    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <RightWorkspaceProvider>
              <SeedTabs branches={branches} />
              <RightWorkspaceDock />
              <RightWorkspaceIconRail expanded />
            </RightWorkspaceProvider>
          </TooltipProvider>,
        );
      });
      expect(container.querySelectorAll('[data-conversation-viewport="true"]')).toHaveLength(1);
      expect(container.querySelector('[data-rendered-agent-branch="agent-b"]')).not.toBeNull();
      const iconFor = (branchId: string) => container.querySelector<HTMLElement>(`[data-right-workspace-rail-dynamic="${agentTranscriptResourceKey(locator(branchId))}"]`);
      expect(iconFor('agent-b')?.getAttribute('aria-pressed')).toBe('true');
      expect(iconFor('agent-a')?.getAttribute('aria-pressed')).toBe('false');

      await act(async () => iconFor('agent-a')?.click());
      expect(container.querySelectorAll('[data-conversation-viewport="true"]')).toHaveLength(1);
      expect(container.querySelector('[data-rendered-agent-branch="agent-a"]')).not.toBeNull();
      expect(container.querySelector('[data-rendered-agent-branch="agent-b"]')).toBeNull();
      expect(iconFor('agent-a')?.getAttribute('aria-pressed')).toBe('true');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('opens a nested Agent link as another workspace Tab', async () => {
    const childId = 'agent-child';
    const launch: AcpUiEventVm = {
      id: 'launch-child',
      seq: 2,
      timestamp: '2Z',
      kind: 'toolCall',
      sessionId: 'session-1',
      content: null,
      title: 'Agent child',
      toolCallId: 'provider-child',
      status: 'running',
      raw: {
        rawInput: { description: 'Nested child' },
        _meta: {
          goldBandConversation: {
            branchId: 'agent-parent',
            launchedAgentExecutionId: childId,
            toolName: 'Agent',
          },
        },
      },
    };
    const projectionVm: NonNullable<AcpSessionVm['timelineProjection']> = {
      todoEntries: [],
      agents: [{
        agentExecutionId: childId,
        parentAgentExecutionId: 'agent-parent',
        executionStatus: 'running',
        eventCount: 1,
        toolCallCount: 0,
        readFileCount: 0,
        writtenFileCount: 0,
        hasAttention: false,
        description: 'Nested child',
        todoEntries: [],
      }],
    };
    const projection = buildAcpTimelineProjection([launch], 'running', projectionVm);
    const avatarPreferences = createDefaultAvatarPreferences();
    avatarPreferences.agent = {
      shape: 'square',
      selectedAvatarId: 'agent-avatar',
      recentAvatars: [{
        id: 'agent-avatar',
        dataUrl: 'data:image/png;base64,AQ==',
        createdAt: '2026-08-02T00:00:00Z',
      }],
    };
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const parentBranches = ['agent-parent'];
    try {
      await act(async () => {
        root.render(
          <AvatarPreferencesProvider preferences={avatarPreferences}>
            <RightWorkspaceProvider>
              <SeedTabs branches={parentBranches} />
              <ACPMessageList
                timeline={projection.timeline}
                sessionStatus="running"
                sending={false}
                branchLocator={locator('agent-parent')}
              />
              <WorkspaceProbe />
            </RightWorkspaceProvider>
          </AvatarPreferencesProvider>,
        );
      });
      const link = container.querySelector<HTMLButtonElement>(`[data-agent-link-branch-id="${childId}"]`);
      expect(link).not.toBeNull();
      const agentAvatar = link?.querySelector('[data-slot="avatar"]');
      expect(agentAvatar).not.toBeNull();
      expect(agentAvatar?.className).toContain('rounded-md');
      await act(async () => {
        link?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      });
      const probe = container.querySelector('output');
      expect(probe?.getAttribute('data-workspace-tab-count')).toBe('2');
      expect(probe?.textContent).toBe('agent-parent,agent-child');
    } finally {
      await act(async () => root.unmount());
    }
  });
});
