/** @vitest-environment jsdom */
// Fix 15FE (PR-46 review): a recent-connection entry with
// `reconnectable: true` must actually reconnect — clicking it calls
// `openRemoteTerminal(entry.connectionRef)` to open a new session of the same
// connection. Entries with `reconnectable: false` (the referenced connection
// was deleted) render as plain text and never trigger a call.
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';

const h = vi.hoisted(() => {
  const state: {
    connections: Record<string, unknown>[];
    recent: Array<Record<string, unknown>>;
    openRemoteCalls: string[];
    detachedCalls: string[];
  } = { connections: [], recent: [], openRemoteCalls: [], detachedCalls: [] };
  return { state };
});

vi.mock('@/api', () => ({
  listServerConnections: () => Promise.resolve(h.state.connections),
  listRecentConnections: () => Promise.resolve(h.state.recent),
  createServerConnection: () => Promise.reject(new Error('not used')),
  updateServerConnection: () => Promise.reject(new Error('not used')),
  deleteServerConnection: () => Promise.reject(new Error('not used')),
  openRemoteTerminal: (connectionId: string) => {
    h.state.openRemoteCalls.push(connectionId);
    return Promise.resolve({ sessionId: 'sess-new', kind: 'remote', status: 'Connecting', cwd: null, label: 'web-01' });
  },
  openDetachedWindow: (kind: string) => {
    h.state.detachedCalls.push(kind);
    return Promise.resolve();
  },
}));

vi.mock('@/lib/feature-availability', () => ({
  useFeatureAvailability: () => ({ remoteConnectionsEnabled: true }),
}));

import { ConnectionsTerminalPage } from '@/pages/ConnectionsTerminalPage';
import { TooltipProvider } from '@/components/ui/tooltip';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  document.body.replaceChildren();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  h.state.connections = [];
  h.state.recent = [];
  h.state.openRemoteCalls = [];
  h.state.detachedCalls = [];
});

const render = async () => {
  Object.assign(globalThis, {
    ResizeObserver: class { observe() {} disconnect() {} unobserve() {} },
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} }),
  });
  await act(async () => {
    root.render(<TooltipProvider><ConnectionsTerminalPage workspaceRoot="/repo" /></TooltipProvider>);
  });
  await act(async () => { await Promise.resolve(); });
};

const recentRows = () => {
  const title = Array.from(host.querySelectorAll('h2')).find((el) => el.textContent?.includes('connections.recent.title'));
  const section = title?.closest('section');
  return section ? Array.from(section.querySelectorAll('.divide-y > div')) : [];
};

const reconnectControl = (row: Element) =>
  Array.from(row.querySelectorAll('button, span')).find((el) => el.textContent?.includes('connections.recent.reconnect'));

const notReconnectableControl = (row: Element) =>
  Array.from(row.querySelectorAll('button, span')).find((el) => el.textContent?.includes('connections.recent.notReconnectable'));

describe('ConnectionsTerminalPage recent reconnect (fix 15FE)', () => {
  it('opens a new session of the same connection when a reconnectable entry is clicked', async () => {
    h.state.connections = [{ id: 'conn-1', name: 'web-01', host: '10.0.0.5', port: 22, username: 'ops', authMethod: 'password', env: 'test', credentialRef: true, jumpRef: null, jumpLabel: null, jumpMissing: false }];
    h.state.recent = [{
      connectionRef: 'conn-1',
      host: '10.0.0.5',
      username: 'ops',
      env: 'test',
      lastConnectedAt: '2026-11-30T10:00:00Z',
      reconnectable: true,
    }];
    await render();

    const row = recentRows()[0];
    expect(row).toBeDefined();
    const control = reconnectControl(row) as HTMLElement;
    expect(control?.tagName).toBe('BUTTON');

    await act(async () => { control.click(); });
    await act(async () => { await Promise.resolve(); });

    expect(h.state.openRemoteCalls).toEqual(['conn-1']);
  });

  it('renders a deleted connection (reconnectable: false) as plain text and never calls open', async () => {
    h.state.recent = [{
      connectionRef: null,
      host: '10.0.0.9',
      username: 'ops',
      env: 'prod',
      lastConnectedAt: '2026-11-29T10:00:00Z',
      reconnectable: false,
    }];
    await render();

    const row = recentRows()[0];
    expect(row).toBeDefined();
    const control = notReconnectableControl(row);
    expect(control).toBeDefined();
    // 已删除连接：纯文本 span，绝不能是按钮
    expect(control?.tagName).not.toBe('BUTTON');
    expect(reconnectControl(row)?.tagName).not.toBe('BUTTON');

    await act(async () => { (control as HTMLElement).click(); });
    await act(async () => { await Promise.resolve(); });

    expect(h.state.openRemoteCalls).toEqual([]);
  });
});
