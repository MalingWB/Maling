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
  listServerConnections: vi.fn().mockResolvedValue([]),
  createServerConnection: vi.fn().mockResolvedValue({ id: 'saved', name: 'Saved', host: 'example.invalid', port: 22 }),
  listDetachedWindows: vi.fn().mockResolvedValue([]),
  subscribeDetachedWindowClosed: vi.fn().mockResolvedValue(() => {}),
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
  closeTerminalSession: vi.fn().mockResolvedValue(undefined),
  openDetachedWindow: vi.fn().mockResolvedValue(undefined),
  pickDirectory: () => {
    h.state.pickCalls += 1;
    return Promise.resolve(h.state.pickResult);
  },
  provideTerminalAuth: () => Promise.resolve(),
  resizeTerminal: () => Promise.resolve(),
  writeTerminalInput: () => Promise.resolve(),
  getTerminalHistory: vi.fn().mockResolvedValue(''),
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

vi.mock('@/components/connections/ConnectionDialog', () => ({
  ConnectionDialog: ({ onSave }: { onSave: (input: object) => void }) => <button data-save onClick={() => onSave({})} />,
}));
import { listServerConnections, openDetachedWindow, listDetachedWindows } from '@/api';
import { ComposerRunConnections } from '@/components/conversation/ComposerAddMenu';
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

const render = async (props: Parameters<typeof TerminalPanel>[0]) => {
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

it('drops stale auth when returning to an already connected workspace', async () => {
  const session = { sessionId: 'quiet', kind: 'remote', scopeKey: 'quiet-root', status: 'AwaitingAuth' };
  h.setSessionList([session]);
  try {
    await render({ scopeKey: 'quiet-root' });
    await act(async () => h.emit({ event: 'authPrompt', sessionId: 'quiet', prompts: [{ text: 'Old code', echo: false }] }));
    expect(host.textContent).toContain('Old code');
    await render({ scopeKey: 'away' });
    h.setSessionList([{ ...session, status: 'Connected' }]);
    await render({ scopeKey: 'quiet-root' });
    expect(host.querySelector('[data-terminal-auth-prompt]')).toBeNull();
  } finally { await act(async () => root.unmount()); }
});

it('ignores a late close failure after switching workspace', async () => {
  let reject!: (error: Error) => void;
  const close = vi.mocked((await import('@/api')).closeTerminalSession);
  close.mockReturnValueOnce(new Promise<void>((_, fail) => { reject = fail; }));
  h.setSessionList(['old', 'new'].map(id => ({ sessionId: id, scopeKey: id, kind: 'remote', status: 'Connected' })));
  try {
    await render({ scopeKey: 'old' });
    await act(async () => host.querySelector<HTMLElement>('[aria-label="terminal.close"]')!.click());
    expect(close).toHaveBeenCalledWith('old');
    await render({ scopeKey: 'new' });
    await act(async () => reject(new Error('late')));
    expect(host.querySelector('[aria-label="terminal.dismissError"]')).toBeNull();
  } finally { await act(async () => root.unmount()); }
});

it('isolates remote history, auth and selection across workspace switches', async () => {
  const history = vi.mocked((await import('@/api')).getTerminalHistory);
  history.mockClear();
  const action = vi.fn(() => null);
  h.setSessionList(['A', 'B', 'A-tree'].map(id => ({ sessionId: id, kind: 'remote', status: 'Connected', scopeKey: id, label: `server-${id}` })));
  try {
    await render({ scopeKey: 'A', windowAction: action });
    expect.soft(history.mock.calls.map(([id]) => id)).toEqual(['A']);
    await render({ scopeKey: 'B', windowAction: action });
    h.setSessionList(h.state.sessionList.map(item => item.sessionId === 'A' ? { ...item, status: 'AwaitingAuth' } : item));
    await act(async () => h.emit({ event: 'authPrompt', sessionId: 'A', scopeKey: 'A', prompts: [{ text: 'Private code', echo: false }] }));
    expect.soft(action).toHaveBeenLastCalledWith('B', false);
    expect.soft(host.textContent).not.toContain('Private code');
    await render({ scopeKey: 'A', windowAction: action });
    expect(action).toHaveBeenLastCalledWith('A', true);
  } finally { await act(async () => root.unmount()); }
});

it('keeps a single controller across two panels and hands off on release', async () => {
  const history = vi.mocked((await import('@/api')).getTerminalHistory);
  history.mockClear();
  h.setSessionList([{ sessionId: 'one', kind: 'local', status: 'Connected', scopeKey: 'same' }, { sessionId: 'ssh', kind: 'remote', status: 'Connected', scopeKey: 'same' }]);
  await render({ detached: true, scopeKey: 'same' });
  const second = createRoot(document.body.appendChild(document.createElement('div')));
  try {
    await act(async () => second.render(<TooltipProvider><TerminalPanel scopeKey="same" /></TooltipProvider>));
    expect.soft(history.mock.calls.map(([id]) => id)).toEqual(['one', 'ssh']);
    await act(async () => root.render(null));
    expect(history).toHaveBeenCalledTimes(4);
  } finally { await act(async () => { second.unmount(); root.unmount(); }); }
});

it('blocks connecting transfers and restores the complete pending challenge', async () => {
  const action = vi.fn(() => null);
  h.setSessionList([{ sessionId: 'ssh', kind: 'remote', status: 'Connecting' }]);
  await render({ windowAction: action });
  try {
    expect.soft(action).toHaveBeenLastCalledWith('ssh', true);
    await act(async () => root.render(null));
    h.setSessionList([{ sessionId: 'ssh', kind: 'remote', status: 'AwaitingAuth', pendingAuth: { message: 'Login', prompts: [{ text: 'User', echo: true }, { text: 'Code', echo: false }] } }]);
    await render({ detached: true });
    expect(Array.from(host.querySelectorAll('input'), input => input.type)).toEqual(['text', 'password']);
  } finally { await act(async () => root.unmount()); }
});

it('blocks panel transfer until the session and authentication state is known', async () => {
  const action = vi.fn(() => null);
  await render({ windowAction: action });
  try {
    expect(action.mock.calls[0]).toEqual([null, true]);
    expect(action).toHaveBeenLastCalledWith(null, false);
  } finally { await act(async () => root.unmount()); }
});

it('does not overwrite the transferred selection while loading the detached panel', async () => {
  h.setSessionList([{ sessionId: 'two', kind: 'remote', status: 'Connected', label: 'server' }]);
  const onSelection = vi.fn();
  await render({ detached: true, initialSessionId: 'two', onSelection });
  try {
    expect(onSelection.mock.calls).toEqual([['two']]);
    expect(host.querySelector('header')).toBeNull();
  } finally { await act(async () => root.unmount()); }
});

it('does not filter panel sessions through the legacy single-window registry', async () => {
  h.setSessionList([{ sessionId: 'one', kind: 'local', status: 'Connected', cwd: '/repo/one' }]);
  vi.mocked(listDetachedWindows).mockResolvedValue([{ label: 'detached-terminal-one' }]);
  await render({});
  try {
    expect(listDetachedWindows).not.toHaveBeenCalled();
    expect(host.querySelector('button[aria-pressed]')).not.toBeNull();
  } finally { await act(async () => root.unmount()); }
});

it('distinguishes local and remote sessions and has no single-session window control', async () => {
  h.setSessionList([{sessionId:'one',kind:'local',cwd:'/repo',status:'Connected'}, {sessionId:'two',kind:'remote',label:'server',status:'Connected'}]);
  await render({});
  try {
    expect(host.querySelectorAll('button[aria-pressed] .lucide-square-terminal')).toHaveLength(1);
    expect(host.querySelectorAll('button[aria-pressed] .lucide-plug')).toHaveLength(1);
    expect(host.querySelector('[data-window-action]')).toBeNull();
  } finally { await act(async () => root.unmount()); }
});

it('does not replay an old handoff after the user selects another session and reopens the panel', async () => {
  const scopeKey = 'handoff-test';
  h.setSessionList(['one', 'two'].map(sessionId => ({ sessionId, scopeKey, kind: 'local', status: 'Connected', cwd: `/repo/${sessionId}` })));
  const selection = { scopeKey, sessionId: 'two' };
  const props = { scopeKey, initialSessionId: selection.sessionId, onSelection: (id: string | null) => { if (id) selection.sessionId = id; } };
  await render(props);
  try {
    await act(async () => host.querySelector<HTMLButtonElement>('button[aria-pressed]')!.click());
    await act(async () => root.render(null));
    await render({ ...props, initialSessionId: selection.sessionId });
    expect(host.querySelector('button[aria-pressed]')?.getAttribute('aria-pressed')).toBe('true');
  } finally { await act(async () => root.unmount()); }
});

it('restores a panel selection without reopening the PTY or hiding its siblings', async () => {
  h.setSessionList(['one', 'two'].map(sessionId => ({ sessionId, kind: 'local', status: 'Connected', cwd: `/repo/${sessionId}` })));
  await render({ initialSessionId: 'two' });
  try {
    const tabs = host.querySelectorAll<HTMLButtonElement>('button[aria-pressed]');
    expect(tabs).toHaveLength(2);
    expect(tabs[1].getAttribute('aria-pressed')).toBe('true');
    expect(openDetachedWindow).not.toHaveBeenCalled();
    expect(h.state.openLocalCalls).toHaveLength(0);
  } finally { await act(async () => root.unmount()); }
});

const flush = async () => {
  await act(async () => {
    await Promise.resolve();
  });
};

const newLocalButton = () =>
  host.querySelector('[aria-label="terminal.newLocal"]') as HTMLButtonElement;
const sessionTabs = (label: string) =>
  Array.from(host.querySelectorAll<HTMLButtonElement>('button[aria-pressed]')).filter(tab => tab.textContent === label);

describe('TerminalPanel worktree-unavailable fallback guard (fix 06)', () => {
  it('publishes quick creation to the composer menu before a stale initial list resolves', async () => {
    let release!: () => void;
    const pending = new Promise<[]>(resolve => { release = () => resolve([]); });
    vi.mocked(listServerConnections).mockClear().mockReturnValue(pending);
    await render({});
    await act(async () => root.render(
      <TooltipProvider>
        <TerminalPanel />
        <ComposerRunConnections scope="run-1" binding={{ kind: 'run', connections: [], onAttach: vi.fn() }} />
      </TooltipProvider>,
    ));
    await act(async () => { host.querySelector('[aria-label="terminal.connect"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
    await act(async () => document.querySelector<HTMLElement>('[data-testid="terminal-quick-create-connection"]')!.click());
    await act(async () => host.querySelector<HTMLElement>('[data-save]')!.click());
    const attachTrigger = host.querySelector('[aria-label="connections.reference.attach"]')!;
    await act(async () => attachTrigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })));
    const savedChoice = () => Array.from(document.querySelectorAll('[role="menuitemcheckbox"]'))
      .find(item => item.textContent?.includes('Saved'));
    expect(savedChoice()).toBeDefined();
    await act(async () => release());
    expect(savedChoice()).toBeDefined();
    expect(listServerConnections).toHaveBeenCalledTimes(1);
    await act(async () => root.unmount());
    vi.mocked(listServerConnections).mockResolvedValue([]);
  });

  it('can close a hidden local session without switching pages at the quota limit', async () => {
    h.setSessionList(Array.from({ length: 8 }, (_, i) => ({ sessionId: `gone-${i}`, kind: 'local', status: 'Connected', scopeKey: 'removed', cwd: `/gone/${i}` })));
    await render({ scopeKey: 'other' });
    expect(newLocalButton().disabled).toBe(true);
    await act(async () => { host.querySelector('[aria-label="terminal.closeOtherLocal"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
    const item = document.querySelector<HTMLElement>('[role="menuitem"]')!;
    expect(item.textContent).toContain('/gone/0');
    await act(async () => item.click());
    expect(newLocalButton().disabled).toBe(true);
    const dialog = document.querySelector('[role="alertdialog"]')!;
    expect(dialog.textContent).toContain('/gone/0');
    expect(dialog.textContent).toContain('gone-0');
    await act(async () => dialog.querySelector<HTMLElement>('[data-slot="alert-dialog-cancel"]')!.click());
    expect(newLocalButton().disabled).toBe(true);
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    await act(async () => { host.querySelector('[aria-label="terminal.closeOtherLocal"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
    await act(async () => document.querySelector<HTMLElement>('[role="menuitem"]')!.click());
    await act(async () => document.querySelector<HTMLElement>('[data-slot="alert-dialog-action"]')!.click());
    expect(newLocalButton().disabled).toBe(false);
    expect(host.querySelector('[aria-label="terminal.close"]')).toBeNull();
  });

  it('lets the global terminal recover all eight slots after workspace removal', async () => {
    h.setSessionList(Array.from({ length: 8 }, (_, i) => ({ sessionId: `gone-${i}`, kind: 'local', status: 'Connected', scopeKey: 'removed', cwd: `/gone/${i}` })));
    await render({ scopeKey: 'other' });
    expect(host.querySelector('[aria-label="terminal.close"]')).toBeNull();
    await render({});
    expect(newLocalButton().disabled).toBe(true);
    const close = host.querySelectorAll<HTMLElement>('[aria-label="terminal.close"]');
    expect(close).toHaveLength(8);
    await act(async () => close[0].click());
    expect(newLocalButton().disabled).toBe(false);
  });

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
    expect(sessionTabs('alpha')).toHaveLength(0);
    await create();
    expect(h.state.openLocalCalls).toEqual(['/alpha', '/alpha', '/beta']);
    expect(h.state.sessionList.map(s => s.scopeKey)).toEqual(['alpha', 'alpha', 'beta']);
    await show('alpha');
    expect(sessionTabs('beta')).toHaveLength(0);
    expect(sessionTabs('alpha')).toHaveLength(2);
    expect(sessionTabs('alpha')[1].getAttribute('aria-pressed')).toBe('true');
  });

  it('keeps a late A creation out of B and recovers it on return', async () => {
    let release!: () => void;
    h.beforeOpen.mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve; }));
    await render({ scopeKey: 'a', activeWorkspacePath: '/first' });
    await act(async () => { newLocalButton().click(); });
    await render({ scopeKey: 'b', activeWorkspacePath: '/second' });
    await act(async () => { newLocalButton().click(); });
    await act(async () => { release(); });
    expect(sessionTabs('first')).toHaveLength(0);
    expect(sessionTabs('second')[0]?.getAttribute('aria-pressed')).toBe('true');
    await render({ scopeKey: 'a', activeWorkspacePath: '/first' });
    expect(sessionTabs('first')).toHaveLength(1);
  });

  it('shows the full workspace path and session label in a shared tooltip on focus', async () => {
    const path = '/workspace/a-very-long-worktree-name';
    try {
      await render({ scopeKey: 'project-1', activeWorkspacePath: path });
      await act(async () => newLocalButton().click());

      const workspace = host.querySelector<HTMLElement>('header h1')!;
      expect(workspace.textContent).toBe('terminal.panelTitle');
      await act(async () => workspace.focus());
      const description = () => document.querySelector('[role="tooltip"]')?.textContent;
      expect(description()).toBe(path);

      const [tab] = sessionTabs('a-very-long-worktree-name');
      await act(async () => tab.focus());
      expect(description()).toBe('a-very-long-worktree-name');
    } finally {
      await act(async () => root.unmount());
    }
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
