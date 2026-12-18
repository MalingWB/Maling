/** @vitest-environment jsdom */
// Fix 15FE (PR-46 review): a recent-connection entry with
// `reconnectable: true` must actually reconnect — clicking it calls
// `openRemoteTerminal(entry.connectionRef)` to open a new session of the same
// connection. Entries with `reconnectable: false` (the referenced connection
// was deleted) render as plain text and never trigger a call.
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';

// F4-9（评审 round 4）：真的接线 i18n，证明所有断言都走结构化锚点——若仍有
// 测试依赖 `t()` 回显 key，这里会立刻碎。setup-i18n.ts 提供资源。
import i18n from '@/i18n';

const h = vi.hoisted(() => {
  const state: {
    connections: Record<string, unknown>[];
    recent: Array<Record<string, unknown>>;
    openRemoteCalls: string[];
    openRemoteRejects: boolean;
    /** C-8：挂起 openRemoteTerminal，用于观察在途期间按钮的全局禁用。 */
    openRemoteHold: boolean;
    releaseOpenRemote: (() => void) | null;
    detachedCalls: string[];
  } = {
    connections: [],
    recent: [],
    openRemoteCalls: [],
    openRemoteRejects: false,
    openRemoteHold: false,
    releaseOpenRemote: null,
    detachedCalls: [],
  };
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
    if (h.state.openRemoteRejects) {
      return Promise.reject({ code: 'terminal.session-limit', params: {} });
    }
    if (h.state.openRemoteHold) {
      return new Promise<void>((resolve) => {
        h.state.releaseOpenRemote = resolve;
      });
    }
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
  h.state.openRemoteRejects = false;
  h.state.openRemoteHold = false;
  h.state.releaseOpenRemote = null;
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

// F4-9（评审 round 4）：行/按钮全部用 data-testid 结构化定位，不再依赖
// i18n key 回显文本——该文件未 import '@/i18n' 时 t() 回显 key，一旦接线
// 修复（真实文案）所有文本匹配都会碎裂。
const recentRows = () =>
  Array.from(host.querySelectorAll('[data-testid="recent-connections"] .divide-y > div'));

const reconnectControl = (row: Element) =>
  row.querySelector('[data-testid="reconnect-button"]');

const notReconnectableControl = (row: Element) =>
  row.querySelector('[data-testid="reconnect-not-reconnectable"]');

it('blocks an out-of-range port in the connection management dialog', async () => {
  await render();
  const create = [...host.querySelectorAll('button')].find(button =>
    button.textContent?.trim() === i18n.t('connections.management.create'));
  await act(async () => { create!.click(); });
  const dialog = document.querySelector('[role="dialog"]')!;
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  const fill = async (id: string, value: string) => {
    const input = dialog.querySelector<HTMLInputElement>(id)!;
    await act(async () => {
      setValue.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };
  await fill('#connection-name', 'Test host');
  await fill('#connection-host', 'example.test');
  await fill('#connection-username', 'ops');
  const save = [...dialog.querySelectorAll('button')].find(button =>
    button.textContent?.trim() === i18n.t('connections.dialog.save'))!;
  expect(save.disabled).toBe(false);
  await fill('#connection-port', '65536');
  expect(save.disabled).toBe(true);
  await act(async () => { root.unmount(); });
});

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

  // C-3（评审 round 2）：重连失败此前写入 dialogError，而它只在 ConnectionDialog
  // 打开时才渲染——重连从不打开弹窗，错误就永久不可见。必须用页面级错误位展示，
  // 且可手动关闭。
  it('shows a page-level error when reconnect fails, without any dialog open (C-3)', async () => {
    h.state.recent = [{
      connectionRef: 'conn-gone',
      host: '10.0.0.8',
      username: 'ops',
      env: 'test',
      lastConnectedAt: '2026-11-30T10:00:00Z',
      reconnectable: true,
    }];
    h.state.openRemoteRejects = true;
    await render();

    const row = recentRows()[0];
    const control = reconnectControl(row) as HTMLElement;
    expect(control?.tagName).toBe('BUTTON');
    await act(async () => { control.click(); });
    await act(async () => { await Promise.resolve(); });

    // 没有任何弹窗打开（DOM 里不存在 dialog role），错误条依然在页面上可见。
    // R3F-3：data-testid 结构化锚点——不再依赖 i18n key 回显（key 会随 i18n
    // 接线修复渲染成真实文案，文本匹配即碎）。
    expect(host.querySelector('[role="dialog"]')).toBeNull();
    const errorBanner = host.querySelector('[data-testid="reconnect-error"]');
    expect(errorBanner).not.toBeNull();

    // 手动关闭后消失
    const dismiss = host.querySelector('[data-testid="reconnect-error-dismiss"]') as HTMLElement | null;
    expect(dismiss).toBeDefined();
    await act(async () => { dismiss!.click(); });
    await act(async () => { await Promise.resolve(); });
    expect(host.querySelector('[data-testid="reconnect-error"]')).toBeNull();
  });

  it('clears the reconnect error banner after a subsequent successful reconnect (C-3)', async () => {
    h.state.recent = [{
      connectionRef: 'conn-1',
      host: '10.0.0.5',
      username: 'ops',
      env: 'test',
      lastConnectedAt: '2026-11-30T10:00:00Z',
      reconnectable: true,
    }];
    h.state.openRemoteRejects = true;
    await render();
    const control = reconnectControl(recentRows()[0]) as HTMLElement;
    await act(async () => { control.click(); });
    await act(async () => { await Promise.resolve(); });
    expect(host.querySelector('[data-testid="reconnect-error"]')).not.toBeNull();

    // 第二次重连成功：错误位被清掉
    h.state.openRemoteRejects = false;
    await act(async () => { control.click(); });
    await act(async () => { await Promise.resolve(); });
    expect(host.querySelector('[data-testid="reconnect-error"]')).toBeNull();
  });

  // C-8（评审 round 1）：重连是全局单飞——一个条目在途时其他条目也必须禁用
  // （旧实现只禁用被点的条目，其他条目可点但函数静默 return，用户无反馈）；
  // 成功必须有页面级可见提示（页面不切换，否则用户无法判断点击是否生效）。
  it('disables every reconnect button while one is in flight and shows a success notice (C-8)', async () => {
    h.state.recent = [
      {
        connectionRef: 'conn-a',
        host: '10.0.0.5',
        username: 'ops',
        env: 'test',
        lastConnectedAt: '2026-11-30T10:00:00Z',
        reconnectable: true,
      },
      {
        connectionRef: 'conn-b',
        host: '10.0.0.6',
        username: 'ops',
        env: 'test',
        lastConnectedAt: '2026-11-30T09:00:00Z',
        reconnectable: true,
      },
    ];
    h.state.openRemoteHold = true;
    await render();

    const buttons = () =>
      Array.from(host.querySelectorAll<HTMLButtonElement>('[data-testid="reconnect-button"]'));
    expect(buttons()).toHaveLength(2);
    expect(buttons().every((button) => !button.disabled)).toBe(true);

    await act(async () => { buttons()[0].click(); });
    await act(async () => { await Promise.resolve(); });

    expect(h.state.openRemoteCalls).toEqual(['conn-a']);
    expect(
      buttons().every((button) => button.disabled),
      'every reconnect button is disabled while one is in flight',
    ).toBe(true);

    // 第二个条目在途期间点击不再发出第二个 open 调用（全局单飞）。
    await act(async () => { buttons()[1].click(); });
    await act(async () => { await Promise.resolve(); });
    expect(h.state.openRemoteCalls).toEqual(['conn-a']);

    // 完成：成功提示可见，按钮恢复可用。
    await act(async () => { h.state.releaseOpenRemote?.(); });
    await act(async () => { await Promise.resolve(); });
    expect(host.querySelector('[data-testid="reconnect-notice"]')).not.toBeNull();
    expect(buttons().every((button) => !button.disabled)).toBe(true);
  });
});
