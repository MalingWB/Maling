// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { PanelEnvironment, PanelResource } from '@/lib/workspace-detached';

const native = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn(), label: 'main' }));
vi.mock('@/api/shared', async (original) => ({
  ...await original<typeof import('@/api/shared')>(),
  invokeCommand: native.invoke,
  isTauriRuntime: () => true,
}));
vi.mock('@tauri-apps/api/webview', () => ({ getCurrentWebview: () => ({ label: native.label }) }));
vi.mock('@tauri-apps/api/event', async (original) => ({ ...await original<typeof import('@tauri-apps/api/event')>(), listen: native.listen }));

const scope = { kind: 'draft' as const, key: 'draft:p', projectId: 'p' };
const environment = { scope, page: { kind: 'conversation-home' } } as PanelEnvironment;
const tree = { kind: 'file-browser', key: 'file-browser:p', scopeKey: scope.key, projectId: 'p', title: 'Workspace', attention: false,
  root: { kind: 'unavailable', reason: 'released', workspacePath: null }, selectedFile: null, browseMain: false } as const satisfies PanelResource;
const file = { kind: 'file', key: 'file:p:/repo/a', scopeKey: scope.key, projectId: 'p', title: 'a', attention: false,
  workspacePath: null, locator: { projectId: 'p', canonicalPath: '/repo/a', relativePath: 'a', scope: 'workspace' }, target: null, targetRevision: 0 } as const;
const browser = { kind: 'browser', key: 'browser', scopeKey: scope.key, title: 'Browser', attention: false } as const;

beforeEach(() => {
  vi.resetModules();
  native.label = 'main';
  native.invoke.mockReset();
  native.listen.mockReset().mockResolvedValue(() => {});
});

describe('workspace window ownership and handoff', () => {
  it('owns the terminal as a panel, independent of the active PTY', async () => {
    const { isPanelResource, panelKey } = await import('@/lib/workspace-detached');
    const terminal = { ...browser, key: 'terminal', kind: 'terminal' } as const;
    expect(isPanelResource(terminal)).toBe(true);
    const key = JSON.stringify([scope.key, 'terminal']);
    expect(panelKey(terminal)).toBe(key);
    const { openWorkspaceWindow } = await import('@/lib/workspace-detached');
    const context = { scopeKey: 'p\0/repo', activeWorkspacePath: '/repo', remoteConnectionsEnabled: true, workspaces: [] };
    const selection = { scopeKey: context.scopeKey, sessionId: 'second' };
    native.invoke.mockResolvedValueOnce({ revision: 0, owners: [] })
      .mockResolvedValueOnce({ revision: 1, owners: [{ key, label: 'workspace-panel-terminal' }] });
    const env = { ...environment, terminal: context };
    await openWorkspaceWindow({ ...terminal, selection }, env);
    await openWorkspaceWindow({ ...terminal, selection: { ...selection, sessionId: 'first' } }, env);
    expect(native.invoke).toHaveBeenCalledWith('workspace_window_open', { transfer: {
      key, title: terminal.title, data: expect.objectContaining({ resource: { ...terminal, selection }, environment: env }),
    } });
    expect(native.invoke.mock.calls.filter(([command]) => command === 'workspace_window_open')).toHaveLength(1);
    expect(native.invoke).toHaveBeenCalledWith('workspace_window_focus', { key });
  });
  it('leaves the main directory view intact when a return expires during preparation', async () => {
    const { acceptPanel } = await import('@/lib/workspace-detached');
    const { conversationDirectoryView } = await import('@/components/workspace/conversation-directory-view');
    const cancellation = new AbortController();
    const returned = acceptPanel({
      resource: tree, environment, file: null, browser: null,
      view: { kind: 'conversation-directory', key: 'expired', value: { expanded: ['old-folder'], selected: null } },
      appearance: { language: 'en', dark: false, theme: '', colorScheme: '', visualQuality: '', materialModel: '', style: '' },
    }, { signal: cancellation.signal });
    cancellation.abort();
    await returned.catch(() => {});
    expect(conversationDirectoryView('expired').expanded).toEqual([]);
  }, 30_000);

  it('carries the pop-out draft revision through capture and rolls back an unacknowledged return', async () => {
    const { acceptPanel, capturePanel } = await import('@/lib/workspace-detached');
    const { sourceControlStore } = await import('@/components/workspace/source-control/source-control-store');
    const resource = {
      ...tree, kind: 'source-control', key: 'source-control:p', title: 'Source control',
      root: { kind: 'available', workspacePath: null },
    } as const satisfies PanelResource;
    const label = 'workspace-panel-source-control';
    try {
      sourceControlStore.setSubject('p', null, 'Original draft');
      const opened = await capturePanel(resource, environment);
      sourceControlStore.clear('p', null);

      native.label = label;
      await acceptPanel(opened);
      sourceControlStore.setSubject('p', null, 'Detached draft');
      const returning = await capturePanel(resource, environment);
      sourceControlStore.clear('p', null);

      native.label = 'main';
      await acceptPanel(opened);
      const rollback = await acceptPanel(returning, { returning: { label, requestId: 'return' } });
      expect(sourceControlStore.session('p', null).subject).toBe('Detached draft');
      expect(rollback).toBeTypeOf('function');
      rollback?.();
      expect(sourceControlStore.session('p', null).subject).toBe('Original draft');
    } finally {
      sourceControlStore.clear('p', null);
    }
  }, 30_000);

  it('scopes navigators to the conversation and deduplicates canonical files and the browser across conversations', async () => {
    const { panelKey, isWorkspaceWindowShell } = await import('@/lib/workspace-detached');
    expect(panelKey(tree)).not.toBe(panelKey({ ...tree, scopeKey: 'other' }));
    expect(panelKey(file)).toBe(panelKey({ ...file, scopeKey: 'other' }));
    expect(panelKey(browser)).toBe(panelKey({ ...browser, scopeKey: 'other' }));
    expect(isWorkspaceWindowShell()).toBe(false);
    native.label = 'workspace-panel-fresh';
    expect(isWorkspaceWindowShell()).toBe(true);
  });

  it('shares pending opens, waits for readiness, focuses an existing owner and ignores stale invalidations', async () => {
    const { panelKey, openWorkspaceWindow, refreshWorkspaceOwners, workspaceWindowOwner } = await import('@/lib/workspace-detached');
    const key = panelKey(tree);
    let complete!: () => void;
    let state = { revision: 1, owners: [] as {key: string; label: string}[] };
    native.invoke.mockImplementation(async (command: string) => {
      if (command === 'workspace_window_owners') return state;
      if (command === 'workspace_window_open') {
        await new Promise<void>(resolve => { complete = resolve; });
        return state;
      }
    });
    const first = openWorkspaceWindow(tree, environment);
    expect(openWorkspaceWindow(tree, environment)).toBe(first);
    await vi.waitFor(() => expect(complete).toBeTypeOf('function'));
    state = { revision: 2, owners: [{ key, label: 'workspace-panel-one' }] };
    complete();
    await first;
    await openWorkspaceWindow(tree, environment);
    expect(native.invoke.mock.calls.filter(([name]) => name === 'workspace_window_open')).toHaveLength(1);
    expect(native.invoke).toHaveBeenCalledWith('workspace_window_focus', { key });
    state = { revision: 1, owners: [] };
    await refreshWorkspaceOwners();
    expect(workspaceWindowOwner(tree)).toBe('workspace-panel-one');
  });

  it('keeps the native owner writable when a later registry read is unavailable, including file aliases', async () => {
    const { fileWorkspaceResourceKey } = await import('@/components/workspace/right-workspace-context');
    const { openWorkspaceWindow, workspaceWindowOwner, watchWorkspaceWindows } = await import('@/lib/workspace-detached');
    const canonical = { ...file, key: fileWorkspaceResourceKey('p', 'D:/repo/a'), locator: { ...file.locator, canonicalPath: 'D:/repo/a' } };
    const alias = { ...canonical, scopeKey: 'other', key: fileWorkspaceResourceKey('p', '//?/D:/REPO/a') };
    const owner = { key: canonical.key, label: 'workspace-panel-editor' };
    const empty = { revision: 0, owners: [] };
    native.invoke.mockResolvedValueOnce(empty);
    await watchWorkspaceWindows();
    native.invoke.mockImplementation(async (command: string) => {
      if (command === 'workspace_window_open') return { revision: 1, owners: [owner] };
      if (command === 'workspace_window_owners') throw Error('registry unavailable');
    });
    await expect(openWorkspaceWindow(canonical, environment)).resolves.toBeUndefined();
    expect(workspaceWindowOwner(alias)).toBe(owner.label);
    await openWorkspaceWindow(alias, environment);
    expect(native.invoke.mock.calls.filter(([command]) => command === 'workspace_window_open')).toHaveLength(1);
    expect(native.invoke).toHaveBeenCalledWith('workspace_window_focus', { key: canonical.key });
  }, 30_000);

  it('recovers the inline resource after close when the main window missed the owner invalidation', async () => {
    const { focusWorkspaceWindow, panelKey, refreshWorkspaceOwners, workspaceWindowOwner } = await import('@/lib/workspace-detached');
    const owner = { key: panelKey(tree), label: 'workspace-panel-old' };
    native.invoke.mockResolvedValueOnce({ revision: 1, owners: [owner] });
    await refreshWorkspaceOwners();
    expect(workspaceWindowOwner(tree)).toBe(owner.label);
    native.invoke.mockImplementation(async (command: string) => {
      if (command === 'workspace_window_focus') throw Error('window unavailable');
      if (command === 'workspace_window_owners') return { revision: 2, owners: [] };
    });
    await expect(focusWorkspaceWindow(tree)).resolves.toBe(false);
    expect(workspaceWindowOwner(tree)).toBeNull();

    native.invoke.mockResolvedValueOnce({ revision: 3, owners: [owner] });
    await refreshWorkspaceOwners();
    native.invoke.mockRejectedValueOnce(Error('focus denied')).mockResolvedValueOnce({ revision: 3, owners: [owner] });
    await expect(focusWorkspaceWindow(tree)).rejects.toThrow('focus denied');
    expect(workspaceWindowOwner(tree)).toBe(owner.label);
  });

  it('releases an unsuccessful open so an immediate retry can create a new owner', async () => {
    const { openWorkspaceWindow } = await import('@/lib/workspace-detached');
    let attempts = 0;
    native.invoke.mockImplementation(async (command: string) => {
      if (command === 'workspace_window_owners') return { revision: 0, owners: [] };
      if (command === 'workspace_window_open') {
        if (++attempts === 1) throw Error('window failed');
        return { revision: 1, owners: [{ key: 'key', label: 'workspace-panel-one' }] };
      }
    });
    await expect(openWorkspaceWindow(tree, environment)).rejects.toThrow('window failed');
    await openWorkspaceWindow(tree, environment);
    expect(attempts).toBe(2);
  });

  it('returns to the presented project, run and selected attempt even after main navigates elsewhere', async () => {
    const { ConversationWorkspaceStore, createConversationWorkspaceScope } = await import('@/components/workspace/right-workspace-context');
    const { presentWorkspaceWindow } = await import('@/lib/workspace-window-main');
    const page = { kind: 'conversation-run', projectId: 'p', taskId: 'task', taskUuid: 'u', runId: 'run', roundId: 'r', nodeId: 'n', attemptId: 'a' } as const;
    window.history.replaceState(null, '', '/chat/remote-tasks');
    const origin = { ...environment, scope: createConversationWorkspaceScope(page), page, path: window.location.pathname };
    const navigate = vi.fn();
    const store = new ConversationWorkspaceStore();
    presentWorkspaceWindow(store, { resource: { ...tree, scopeKey: origin.scope.key }, environment: origin }, true, navigate);
    expect(navigate).toHaveBeenCalledWith(page, origin);
    expect(store.peek(origin.scope).activeTabKey).toBe(tree.key);
  }, 30_000);

  it('keeps native close in the current conversation and explicitly returns a file beside a detached navigator', async () => {
    const { ConversationWorkspaceStore } = await import('@/components/workspace/right-workspace-context');
    const { presentWorkspaceWindow } = await import('@/lib/workspace-window-main');
    const { panelKey, refreshWorkspaceOwners } = await import('@/lib/workspace-detached');
    native.invoke.mockResolvedValue({ revision: 2, owners: [{ key: panelKey(tree), label: 'workspace-panel-tree' }] });
    await refreshWorkspaceOwners();
    const store = new ConversationWorkspaceStore();
    const navigate = vi.fn();
    presentWorkspaceWindow(store, { resource: tree, environment }, false, navigate);
    expect(store.peek(scope).tabs).toHaveLength(0);
    expect(navigate).not.toHaveBeenCalled();
    presentWorkspaceWindow(store, { resource: tree, environment }, true, navigate);
    presentWorkspaceWindow(store, { resource: file, environment }, true, navigate);
    expect(store.peek(scope).tabs.map(tab => tab.key)).toEqual([tree.key, file.key]);
    expect(store.peek(scope).activeTabKey).toBe(file.key);
    presentWorkspaceWindow(store, { resource: { ...file, title: 'Updated' }, environment }, false, navigate);
    expect(store.peek(scope).tabs.at(-1)?.title).toBe('Updated');
    expect(navigate).toHaveBeenCalledTimes(2);
  }, 30_000);
});
