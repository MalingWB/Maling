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
  openLocalTerminal: (cwd: string) => {
    h.state.openLocalCalls.push(cwd);
    return Promise.resolve({ sessionId: `local-${h.state.openLocalCalls.length}`, kind: 'local', status: 'Connected', cwd, label: 'local' });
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
import { isWorkLocationUnavailable } from '@/lib/workspace-root';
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

const render = async (props: { workspaceRoot?: string | null; activeWorkspacePath?: string | null; activeWorkspaceUnavailable?: boolean }) => {
  Object.assign(globalThis, {
    ResizeObserver: class { observe() {} disconnect() {} unobserve() {} },
  });
  await act(async () => {
    root.render(
      <TooltipProvider>
        <TerminalPanel workspaceRoot={props.workspaceRoot} activeWorkspacePath={props.activeWorkspacePath} activeWorkspaceUnavailable={props.activeWorkspaceUnavailable} />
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
