/** @vitest-environment jsdom */
// Fix 06 (PR-46 review): a session whose worktree is released or unresolved
// must never fall back to the main repository root when creating a local
// terminal — the shell would silently act on main-repo files. The unavailable
// state (both reasons: 'released' and 'unresolved') propagates from
// WorkspaceShell to the terminal creation entry point; before the user
// explicitly picks a directory, no shell is auto-created. A normal worktree
// conversation still opens in its own directory.
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';

const h = vi.hoisted(() => {
  const state: {
    listeners: Array<(event: Record<string, unknown>) => void>;
    sessionList: Record<string, unknown>[];
    openLocalCalls: string[];
    pickCalls: number;
    pickResult: string | null;
  } = { listeners: [], sessionList: [], openLocalCalls: [], pickCalls: 0, pickResult: null };
  return {
    state,
    beforeOpen: vi.fn<() => Promise<void>>(),
    emit(event: Record<string, unknown>) {
      for (const listener of state.listeners) listener(event);
    },
    setSessionList(next: typeof state.sessionList) { state.sessionList = next; },
  };});

vi.mock('@/api', () => ({
  listTerminalSessions: () => Promise.resolve(h.state.sessionList),
  listServerConnections: () => Promise.resolve([]),
  listDetachedWindows: () => Promise.resolve([]),
  subscribeDetachedWindowClosed: () => Promise.resolve(() => {}),
  subscribeTerminalEvents: (listener: (event: Record<string, unknown>) => void) => {
    h.state.listeners.push(listener);
    return Promise.resolve(() => {
      const index = h.state.listeners.indexOf(listener);
      if (index >= 0) h.state.listeners.splice(index, 1);
    });
  },
  openLocalTerminal: async (cwd: string, scopeKey?: string) => {
    await h.beforeOpen();
    h.state.openLocalCalls.push(cwd);
    const session = { sessionId: `local-${h.state.openLocalCalls.length}`, kind: 'local', status: 'Connected', cwd, scopeKey };
    h.setSessionList([...h.state.sessionList, session]);
    return Promise.resolve(session);
  },
  openRemoteTerminal: () => Promise.reject(new Error('not used')),
  closeTerminalSession: () => Promise.resolve(),
  openDetachedWindow: () => Promise.resolve(),
  pickDirectory: () => {
    h.state.pickCalls += 1;
    return Promise.resolve(h.state.pickResult);
  },
  provideTerminalAuth: () => Promise.resolve(),
  resizeTerminal: () => Promise.resolve(),
  writeTerminalInput: () => Promise.resolve(),
  getTerminalHistory: () => Promise.resolve(''),
}));

vi.mock('@/lib/feature-availability', () => ({
  useFeatureAvailability: () => ({ remoteConnectionsEnabled: true }),
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    element = document.createElement('div');
    options = {};
    loadAddon() {}
    open() {}
    onData() { return { dispose() {} }; }
    onSelectionChange() { return { dispose() {} }; }
    onResize() { return { dispose() {} }; }
    hasSelection() { return false; }
    getSelection() { return ''; }
    clearSelection() {}
    attachCustomKeyEventHandler() {}
    attachCustomWheelEventHandler() {}
    paste() {}
    scrollLines() {}
    buffer = { active: { viewportY: 0, length: 1 } };
    cols = 80;
    rows = 24;
    write() {}
    focus() {}
    dispose() {}
  },
}));

vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { loadAddon() {} fit() {} dispose() {} } }));

import { TerminalPanel } from '@/components/terminal/TerminalPanel';
import { TooltipProvider } from '@/components/ui/tooltip';
import { isWorkLocationUnavailable, terminalWorkspace } from '@/lib/workspace-root';
import type { SessionWorkLocationVm } from '@/types';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  document.body.replaceChildren();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  h.setSessionList([]);
  h.state.listeners.length = 0;
  h.state.openLocalCalls.length = 0;
  h.state.pickCalls = 0;
  h.state.pickResult = null;
});

const render = async (props: { scopeKey?: string; workspaceRoot?: string | null; activeWorkspacePath?: string | null; activeWorkspaceUnavailable?: boolean }) => {
  Object.assign(globalThis, {
    ResizeObserver: class { observe() {} disconnect() {} unobserve() {} },
  });
  await act(async () => {
    root.render(
      <TooltipProvider>
        <TerminalPanel {...props} />
      </TooltipProvider>,
    );
  });
};

const flush = async () => {
  await act(async () => {
    await Promise.resolve();
  });
};

const newLocalButton = () =>
  host.querySelector('[aria-label="terminal.newLocal"]') as HTMLButtonElement;

describe('TerminalPanel worktree-unavailable fallback guard (fix 06)', () => {
  it('uses the exact sidebar project and isolates worktrees without borrowing the first root', () => {
    const projects = ['A', 'B'].map(projectId => ({ projectId, name: projectId, workspacePath: `/${projectId}` }));
    const resolve = (location?: SessionWorkLocationVm) => terminalWorkspace(projects, 'B', location);
    expect(resolve().activeWorkspacePath).toBe('/B');
    expect(resolve({ kind: 'main' }).scopeKey).toBe(resolve().scopeKey);
    const tree = resolve({ kind: 'worktree', path: 'D:/Repo/Tree' });
    expect(tree.activeWorkspacePath).toBe('D:/Repo/Tree');
    expect(tree.scopeKey).not.toBe(resolve().scopeKey);
    expect(resolve({ kind: 'worktree', path: 'd:\\repo\\tree\\' }).scopeKey).toBe(tree.scopeKey);
    expect(resolve({ kind: 'unavailable', reason: 'released', path: '/old' }).activeWorkspacePath).toBeNull();
    expect(terminalWorkspace(projects, 'missing', null).activeWorkspacePath).toBeNull();
    expect(terminalWorkspace(projects, null, null).activeWorkspacePath).toBeNull();
  });

  it('isolates local sessions and restores the selected tab after A → B → A', async () => {
    const show = (id: string) => render({ scopeKey: id, activeWorkspacePath: `/${id}` });
    const create = () => act(async () => { newLocalButton().click(); });
    await show('alpha');
    await create();
    await create();
    await show('beta');
    expect(host.querySelector('[title="alpha"]')).toBeNull();
    await create();
    expect(h.state.openLocalCalls).toEqual(['/alpha', '/alpha', '/beta']);
    expect(h.state.sessionList.map(s => s.scopeKey)).toEqual(['alpha', 'alpha', 'beta']);
    await show('alpha');
    expect(host.querySelector('[title="beta"]')).toBeNull();
    expect(host.querySelectorAll('button[title="alpha"]')).toHaveLength(2);
    expect(host.querySelectorAll('button[title="alpha"]')[1].getAttribute('aria-pressed')).toBe('true');
  });

  it('keeps a late A creation out of B and recovers it on return', async () => {
    let release!: () => void;
    h.beforeOpen.mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve; }));
    await render({ scopeKey: 'a', activeWorkspacePath: '/first' });
    await act(async () => { newLocalButton().click(); });
    await render({ scopeKey: 'b', activeWorkspacePath: '/second' });
    await act(async () => { newLocalButton().click(); });
    await act(async () => { release(); });
    expect(host.querySelector('button[title="first"]')).toBeNull();
    expect(host.querySelector('button[title="second"]')?.getAttribute('aria-pressed')).toBe('true');
    await render({ scopeKey: 'a', activeWorkspacePath: '/first' });
    expect(host.querySelector('button[title="first"]')).not.toBeNull();
  });

  it('requires an explicit selection after the backend rejects a missing path', async () => {
    h.beforeOpen.mockRejectedValueOnce({ code: 'terminal.invalid-cwd' });
    await render({ scopeKey: 'deleted', activeWorkspacePath: '/deleted' });
    await act(async () => { newLocalButton().click(); });
    h.state.pickResult = '/picked';
    await act(async () => { newLocalButton().click(); });
    expect(h.state.openLocalCalls).toEqual(['/picked']);
    expect(h.state.sessionList[0].scopeKey).toBe('deleted');
  });

  it('does not auto-create a shell in the repo root when the worktree is released', async () => {
    // WorkspaceShell passes the repo root as the path fallback for an
    // unavailable location; the panel must refuse to preset it.
    await render({ workspaceRoot: '/repo', activeWorkspacePath: '/repo', activeWorkspaceUnavailable: true });
    await flush();
    // User cancels the explicit picker: no shell anywhere.
    await act(async () => { newLocalButton().click(); });
    await flush();
    expect(h.state.openLocalCalls).toEqual([]);
    expect(h.state.pickCalls).toBe(1);
  });

  it('opens the shell in the explicitly picked directory, never the repo root', async () => {
    h.state.pickResult = '/picked/dir';
    await render({ workspaceRoot: '/repo', activeWorkspacePath: '/repo', activeWorkspaceUnavailable: true });
    await flush();
    await act(async () => { newLocalButton().click(); });
    await flush();
    expect(h.state.openLocalCalls).toEqual(['/picked/dir']);
  });

  it('still opens a normal worktree conversation in its own directory', async () => {
    await render({ workspaceRoot: '/repo', activeWorkspacePath: '/wt/feature', activeWorkspaceUnavailable: false });
    await flush();
    await act(async () => { newLocalButton().click(); });
    await flush();
    expect(h.state.openLocalCalls).toEqual(['/wt/feature']);
    expect(h.state.pickCalls).toBe(0);
  });

  it('maps both unavailable reasons (released, unresolved) and never maps main/worktree', () => {
    const released: SessionWorkLocationVm = { kind: 'unavailable', reason: 'released', path: '/wt/gone' };
    const unresolved: SessionWorkLocationVm = { kind: 'unavailable', reason: 'unresolved' };
    const main: SessionWorkLocationVm = { kind: 'main' };
    const worktree: SessionWorkLocationVm = { kind: 'worktree', path: '/wt/feature' };
    expect(isWorkLocationUnavailable(released)).toBe(true);
    expect(isWorkLocationUnavailable(unresolved)).toBe(true);
    expect(isWorkLocationUnavailable(main)).toBe(false);
    expect(isWorkLocationUnavailable(worktree)).toBe(false);
    expect(isWorkLocationUnavailable(null)).toBe(false);
    expect(isWorkLocationUnavailable(undefined)).toBe(false);
  });
});
