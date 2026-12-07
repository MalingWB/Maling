/** @vitest-environment jsdom */

import { act, StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// `t` 跨渲染稳定（容器多个回调/渲染依赖 [t]）；返回 key 本身便于断言。
const stableMocks = vi.hoisted(() => ({ t: (key: string) => key }));
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: stableMocks.t }),
  initReactI18next: { type: '3rdParty', init: () => {} },
}));

vi.mock('@/i18n', () => ({ displayAppError: () => 'mock-error' }));

vi.mock('lucide-react', () => ({
  ChevronDown: () => null,
  ExternalLink: () => null,
  Folders: () => null,
  Globe: () => null,
  ListFilter: () => null,
  Loader2: () => null,
  RotateCw: () => null,
  Search: () => null,
  Settings: () => null,
  User: () => null,
  Wifi: () => null,
  WifiOff: () => null,
}));

vi.mock('@/lib/utils', () => ({
  cn: (...args: unknown[]) => args.filter(Boolean).join(' '),
}));

// composer draft：暴露 prefill spy，断言 claim 预填参数。
const draftMocks = vi.hoisted(() => ({ prefill: vi.fn() }));
vi.mock('@/lib/conversation-composer-draft', () => ({
  useConversationComposerDraft: () => ({ prefill: draftMocks.prefill }),
}));

vi.mock('@/components/PageScaffold', () => ({
  Page: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  PageHeader: ({ title, icon, actions }: { title?: ReactNode; icon?: ReactNode; actions?: ReactNode }) => (
    <div>
      <span data-testid="header-icon">{icon}</span>
      <div data-testid="title">{title}</div>
      <div data-testid="actions">{actions}</div>
    </div>
  ),
}));

// Select 桩成原生 <select>：onChange → onValueChange，便于 jsdom 触发来源/过滤切换。
vi.mock('@/components/ui/select', () => ({
  Select: ({ value, onValueChange, children }: { value?: string; onValueChange?: (v: string) => void; children?: ReactNode }) => (
    <select value={value} onChange={(e) => onValueChange?.(e.target.value)}>{children}</select>
  ),
  SelectTrigger: () => null,
  SelectContent: ({ children }: { children?: ReactNode }) => <>{children}</>,
  SelectItem: ({ value, children }: { value: string; children?: ReactNode }) => <option value={value}>{children}</option>,
  SelectValue: () => null,
}));

// Popover 桩：始终渲染 trigger + content 内联，使测试可直接交互 workspace picker 行。
vi.mock('@/components/ui/popover', () => ({
  Popover: ({ children }: { children?: ReactNode }) => <>{children}</>,
  PopoverTrigger: ({ children }: { children?: ReactNode }) => <>{children}</>,
  PopoverContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
}));

// AlertDialog/Separator 桩已随工作区手动移除入口一并删除（强镜像：无本地移除）。

vi.mock('@/components/ui/button', () => ({
  Button: (props: Record<string, unknown> & { children?: ReactNode }) => (
    <button {...(props as object)}>{props.children}</button>
  ),
}));
vi.mock('@/components/ui/tooltip', () => ({
  Tooltip: ({ children }: { children?: ReactNode }) => <>{children}</>,
  TooltipTrigger: ({ children }: { children?: ReactNode }) => <>{children}</>,
  TooltipContent: ({ children }: { children?: ReactNode }) => <span>{children}</span>,
}));

// Board 桩：渲染收到的 issue 卡/直接任务 + prepare/rerun/remove/open 触发按钮 + 降级提示，
// 把容器逻辑与看板内部解耦（分桶/门控在看板组件单测固化；桩里按原始数据恒暴露入口）。
// 纯函数（hasActiveTask 等）用原模块实现——容器分支判定消费的是真实契约。
vi.mock('@/components/conversation/RemoteTaskBoard', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/components/conversation/RemoteTaskBoard')>()),
  RemoteTaskBoard: ({ issues, directTasks, busyKey, syncDegraded, onPrepare, onRerun, onRemoveCard, onRemoveDirectTask, onSelectRun }: {
    issues: { issueId: string; title: string; tasks: { id: string; status: string; projectId?: string | null; localTaskId?: string | null; runId?: string | null }[] }[];
    directTasks: { id: string; title: string; status: string; projectId?: string | null; localTaskId?: string | null; runId?: string | null }[];
    busyKey: string | null;
    syncDegraded: boolean;
    onPrepare: (t: unknown) => void;
    onRerun: (card: unknown, t: unknown) => void;
    onRemoveCard: (card: unknown) => void;
    onRemoveDirectTask: (t: unknown) => void;
    onSelectRun: (p: string, t: string, r: string) => void;
  }) => (
    <div data-testid="board">
      {syncDegraded && <div data-testid="remote-board-sync-degraded" />}
      {issues.map((card) => (
        <div key={card.issueId} data-testid={`issue-${card.issueId}`}>
          <span>{card.title}</span>
          {card.tasks.filter((t) => t.status === 'queued').map((t) => (
            <button key={`p-${t.id}`} aria-label="conversation.sidebar.remoteTasks.executeTask" onClick={() => onPrepare(t)} />
          ))}
          {card.tasks.filter((t) => t.status === 'completed' || t.status === 'failed').map((t) => (
            <button key={`r-${t.id}`} aria-label="conversation.sidebar.remoteTasks.rerunTask" onClick={() => onRerun(card, t)} />
          ))}
          <button aria-label="conversation.sidebar.remoteTasks.removeTask" onClick={() => onRemoveCard(card)} />
        </div>
      ))}
      {directTasks.map((t) => (
        <div key={t.id} data-testid={`task-${t.id}`}>
          <span>{t.title}</span>
          {t.status === 'queued' && (
            <button aria-label="conversation.sidebar.remoteTasks.executeTask" onClick={() => onPrepare(t)} />
          )}
          <button aria-label="conversation.sidebar.remoteTasks.removeTask" onClick={() => onRemoveDirectTask(t)} />
        </div>
      ))}
      <span data-hidden-busy-key={busyKey ?? ''} />
    </div>
  ),
}));

// 连接/设置两弹窗桩：暴露 open 供容器断言「连接按钮开确认弹窗 / 设置 icon 开地址设置」
// （弹窗内部行为在各自专属套件覆盖）；两弹窗互斥单飞行。
vi.mock('@/components/conversation/MulticaConnectDialog', () => ({
  MulticaConnectDialog: ({ open }: { open: boolean }) =>
    open ? <div data-testid="connect-dialog" /> : null,
}));
vi.mock('@/components/conversation/MulticaConnectionSettingsDialog', () => ({
  MulticaConnectionSettingsDialog: ({ open }: { open: boolean }) =>
    open ? <div data-testid="address-settings-dialog" /> : null,
}));

const mocks = vi.hoisted(() => ({
  getRemoteIssueBoard: vi.fn(),
  getMulticaSettings: vi.fn(),
  requestMulticaWorkspaceSync: vi.fn(),
  getRemoteTaskRequirement: vi.fn(),
  removeRemoteCompletedTask: vi.fn(),
  removeRemoteCompletedIssueTasks: vi.fn(),
  rerunRemoteTask: vi.fn(),
  setActiveMulticaWorkspace: vi.fn(),
  openExternalUrl: vi.fn(),
  subscribeRemoteTaskUpdates: vi.fn(),
  subscribeRemoteSourceSettingsUpdates: vi.fn(),
}));

vi.mock('@/api', () => ({
  getRemoteIssueBoard: mocks.getRemoteIssueBoard,
  getMulticaSettings: mocks.getMulticaSettings,
  requestMulticaWorkspaceSync: mocks.requestMulticaWorkspaceSync,
  getRemoteTaskRequirement: mocks.getRemoteTaskRequirement,
  removeRemoteCompletedTask: mocks.removeRemoteCompletedTask,
  removeRemoteCompletedIssueTasks: mocks.removeRemoteCompletedIssueTasks,
  rerunRemoteTask: mocks.rerunRemoteTask,
  setActiveMulticaWorkspace: mocks.setActiveMulticaWorkspace,
  openExternalUrl: mocks.openExternalUrl,
  subscribeRemoteTaskUpdates: mocks.subscribeRemoteTaskUpdates,
  subscribeRemoteSourceSettingsUpdates: mocks.subscribeRemoteSourceSettingsUpdates,
}));

import {
  RemoteTaskManagementPage,
  mergeBoardSnapshot,
  filterCardsByIssueKind,
  filterCardsBySearch,
} from '@/pages/RemoteTaskManagementPage';
import type { RemoteIssueBoardVm, RemoteIssueVm, RemoteTaskVm, RemoteWorkspaceBoardVm } from '@/types';

const noopUnlisten = () => {};
const {
  getRemoteIssueBoard,
  getMulticaSettings,
  getRemoteTaskRequirement,
  rerunRemoteTask,
  setActiveMulticaWorkspace,
  subscribeRemoteTaskUpdates,
  subscribeRemoteSourceSettingsUpdates,
} = mocks;

function task(overrides: Partial<RemoteTaskVm> = {}): RemoteTaskVm {
  return {
    id: 'rt-1',
    issueRef: null,
    status: 'queued',
    workspaceId: 'ws-004',
    title: 'Task',
    requirement: null,
    lastActivityAt: null,
    localTaskId: null,
    runId: null,
    projectId: null,
    kind: null,
    readiness: null,
    attachments: [],
    rerunOfTaskId: null,
    dpmsLinkPending: false,
    ...overrides,
  };
}

function issueCard(overrides: Partial<RemoteIssueVm> = {}): RemoteIssueVm {
  return {
    issueId: 'issue-1',
    issueKey: 'GB-1',
    title: 'Issue',
    statusCategory: 'todo',
    statusName: null,
    updatedAt: null,
    kind: null,
    tasks: [],
    dpmsLinkPending: false,
    ...overrides,
  };
}

function boardOf(issues: RemoteIssueVm[], directTasks: RemoteTaskVm[] = []): RemoteWorkspaceBoardVm {
  return { syncComplete: true, issues, directTasks };
}

function baseVm(overrides: Partial<RemoteIssueBoardVm> = {}): RemoteIssueBoardVm {
  return {
    source: 'multica',
    bindingGeneration: 0,
    connected: true,
    workspaces: [],
    boardsByWorkspace: {},
    lastActiveWorkspaceId: null,
    authInvalidated: false,
    ...overrides,
  };
}

function baseSettings(overrides: Record<string, unknown> = {}) {
  return {
    bindingGeneration: 0,
    enabled: true,
    toggleLocked: false,
    multicaBaseUrl: 'https://m.example',
    multicaAppUrl: 'https://app.example',
    patSet: true,
    daemonIdSet: true,
    workspaces: [],
    activeWorkspaceId: null,
    connected: true,
    connectedAccount: { name: 'Demo', email: 'demo@example.com' },
    addressOverrideSet: false,
    ...overrides,
  };
}

const ws004 = { id: 'ws-004', name: '004', slug: 'ws-004', provider: 'claude-acp' };
const ws005 = { id: 'ws-005', name: '005', slug: 'ws-005', provider: 'claude-acp' };

const roots: ReturnType<typeof createRoot>[] = [];

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // An intentionally unconsumed once response (or an early assertion failure) must
  // not become the next page's mount response. Clearing call history is insufficient.
  vi.resetAllMocks();
  mocks.removeRemoteCompletedTask.mockResolvedValue(undefined);
  mocks.removeRemoteCompletedIssueTasks.mockResolvedValue(undefined);
  mocks.requestMulticaWorkspaceSync.mockResolvedValue(undefined);
  getMulticaSettings.mockResolvedValue(baseSettings());
  setActiveMulticaWorkspace.mockResolvedValue(baseSettings());
  subscribeRemoteTaskUpdates.mockResolvedValue(noopUnlisten);
  subscribeRemoteSourceSettingsUpdates.mockResolvedValue(noopUnlisten);
});

afterEach(() => {
  act(() => roots.splice(0).forEach((root) => root.unmount()));
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.body.innerHTML = '';
});

async function flushAsync() {
  // single-flight 刷新链（fetch + finally + pending 重跑）需要多个 microtask tick。
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve();
  }
}

async function renderPage(
  onSelectRun = vi.fn(),
  onPrepareRemoteTask = vi.fn(),
) {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  roots.push(root);
  await act(async () => {
    root.render(
      <RemoteTaskManagementPage
        onSelectRun={onSelectRun}
        onPrepareRemoteTask={onPrepareRemoteTask}
      />,
    );
  });
  // flush mount fetch（board + settings）+ 订阅 promise。
  await act(async () => { await flushAsync(); });
  return { container, onSelectRun, onPrepareRemoteTask };
}

describe('RemoteTaskManagementPage (container)', () => {
  it('fetches board + settings on mount and subscribes to both update channels', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm());
    await renderPage();

    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    expect(getMulticaSettings).toHaveBeenCalledTimes(1);
    expect(subscribeRemoteTaskUpdates).toHaveBeenCalledTimes(1);
    expect(subscribeRemoteSourceSettingsUpdates).toHaveBeenCalledTimes(1);
  });

  it('shows the connect prompt when not connected', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ connected: false }));
    const { container } = await renderPage();

    expect(container.textContent).toContain('conversation.sidebar.remoteTasks.emptyTitle');
    expect(container.textContent).toContain('conversation.sidebar.remoteTasks.connectButton');
    // 设置 icon（连接地址入口）与连接按钮并列，仅未连接空态渲染。
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.connectionSettings"]')).not.toBeNull();
  });

  it('opens the connect confirm dialog from the connect button (M5-ay: 先弹窗确认地址)', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ connected: false }));
    const { container } = await renderPage();

    const connectBtn = Array.from(container.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'conversation.sidebar.remoteTasks.connectButton',
    ) as HTMLButtonElement;
    expect(connectBtn).toBeTruthy();
    await act(async () => { connectBtn.click(); });

    // 连接按钮只开确认弹窗；连接动作与地址设置弹窗互斥不出现。
    expect(container.querySelector('[data-testid="connect-dialog"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="address-settings-dialog"]')).toBeNull();
  });

  // M5-dg：PAT 失效（401 过期/吊销）→ 重登录态优先于一切看板状态——快照保留语义不适用。
  it('shows the re-login panel when the PAT is invalidated and hides the toolbar', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      authInvalidated: true,
      boardsByWorkspace: {},
    }));
    const { container } = await renderPage();

    expect(container.textContent).toContain('remote.taskManagement.authInvalidated.title');
    expect(container.querySelector('[data-testid="board"]')).toBeNull();
    expect(container.querySelector('[data-testid="remote-board-toolbar"]')).toBeNull();
    const reconnectBtn = Array.from(container.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'remote.taskManagement.authInvalidated.reconnect',
    ) as HTMLButtonElement;
    expect(reconnectBtn).toBeTruthy();
  });

  it('opens the connect confirm dialog from the re-login button (reconnect reuses the connect flow)', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], authInvalidated: true }));
    const { container } = await renderPage();

    const reconnectBtn = Array.from(container.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'remote.taskManagement.authInvalidated.reconnect',
    ) as HTMLButtonElement;
    await act(async () => { reconnectBtn.click(); });

    expect(container.querySelector('[data-testid="connect-dialog"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="address-settings-dialog"]')).toBeNull();
  });

  it('opens the address settings dialog from the settings icon', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ connected: false }));
    const { container } = await renderPage();

    const gearBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.connectionSettings"]') as HTMLButtonElement;
    expect(gearBtn).toBeTruthy();
    await act(async () => { gearBtn.click(); });

    expect(container.querySelector('[data-testid="address-settings-dialog"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="connect-dialog"]')).toBeNull();
  });

  // 强镜像：绑定列表 ≡ 成员资格列表，本地无「添加工作区」入口；空态给平台跳转引导去加入。
  it('shows the auto-mirror empty state with a platform entry when connected but no workspaces are bound', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [] }));
    const { container } = await renderPage();

    expect(container.textContent).toContain('conversation.sidebar.remoteTasks.noWorkspacesBound');
    expect(container.textContent).not.toContain('conversation.sidebar.remoteTasks.addWorkspace');
    const openBtn = container.querySelector('button[aria-label="remote.taskManagement.openPlatform"]') as HTMLButtonElement;
    expect(openBtn).toBeTruthy();
    await act(async () => { openBtn.click(); });
    expect(mocks.openExternalUrl).toHaveBeenCalledWith('https://app.example');
  });

  // 冷启动即失败（设计 §3.5-4）：不出半成品看板，显示错误 + 重试入口；重试成功后出板。
  it('shows the cold-start error with a retry entry when the first board fetch fails, and recovers on retry', async () => {
    getRemoteIssueBoard.mockRejectedValueOnce(new Error('boom'));
    const { container } = await renderPage();

    expect(container.querySelector('[data-testid="board"]')).toBeNull();
    expect(container.textContent).toContain('remote.taskManagement.syncUnavailable');
    expect(container.textContent).toContain('mock-error');
    // 重试按钮（common.retry）出现在错误面板。
    const retryBtn = Array.from(container.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'common.retry',
    ) as HTMLButtonElement;
    expect(retryBtn).toBeTruthy();

    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([issueCard({ issueId: 'i-1', title: 'Recovered' })]) },
    }));
    await act(async () => { retryBtn.click(); });
    await act(async () => { await flushAsync(); });

    expect(container.querySelector('[data-testid="board"]')).toBeTruthy();
    expect(container.textContent).toContain('Recovered');
  });

  // 同步失败保留语义（设计 §3.5-4）：已有成功快照 + 本轮拉取失败 → 保留板面 + 降级提示（不弹错误）。
  it('keeps the previous board with a degraded notice when a later fetch fails', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([issueCard({ issueId: 'i-1', title: 'Snapshot' })]) },
    }));
    const { container } = await renderPage();
    expect(container.textContent).toContain('Snapshot');
    expect(container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeNull();

    getRemoteIssueBoard.mockRejectedValueOnce(new Error('flaky'));
    const refreshBtn = container.querySelector('button[aria-label="common.refresh"]') as HTMLButtonElement;
    await act(async () => { refreshBtn.click(); });
    await act(async () => { await flushAsync(); });

    // 上一轮成功快照保留 + 降级提示出现；不进入冷启动错误分支。
    expect(container.textContent).toContain('Snapshot');
    expect(container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeTruthy();
  });

  // 选定空间本轮同步失败且无上一轮快照（冷启动部分失败）→ 降级面板 + 重试，不出空 6 列。
  it('shows the sync-unavailable panel with retry when the selected workspace never synced', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004, ws005],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([issueCard({ title: 'Only004' })]) },
    }));
    const { container } = await renderPage();

    // 切到从未成功同步的 ws-005 → 降级面板（非空看板、非错误）。
    const pickBtn = container.querySelector('[data-testid="ws-pick-ws-005"]') as HTMLButtonElement;
    await act(async () => { pickBtn.click(); });
    await act(async () => { await flushAsync(); });

    expect(container.querySelector('[data-testid="board"]')).toBeNull();
    expect(container.textContent).toContain('remote.taskManagement.syncUnavailable');
    const retryBtn = Array.from(container.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'common.retry',
    ) as HTMLButtonElement;
    expect(retryBtn).toBeTruthy();
  });

  it('renders only the effective workspace\'s board (default = lastActiveWorkspaceId)', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004, ws005],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-a', title: 'Card A' })]),
        'ws-005': boardOf([issueCard({ issueId: 'i-b', title: 'Card B' })]),
      },
    }));
    const { container } = await renderPage();

    expect(container.textContent).toContain('Card A');
    // 默认 lastActive = ws-004 → ws-005 的卡不展示。
    expect(container.textContent).not.toContain('Card B');
  });

  it('switches the workspace via the popover picker and reads its board without unrelated requests', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004, ws005],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-a', title: 'Card A' })]),
        'ws-005': boardOf([issueCard({ issueId: 'i-b', title: 'Card B' })]),
      },
    }));
    const { container } = await renderPage();

    // 工作空间 Popover picker 每行一个 data-testid="ws-pick-{id}" 按钮。
    const pickBtn = container.querySelector('[data-testid="ws-pick-ws-005"]') as HTMLButtonElement;
    expect(pickBtn).toBeTruthy();

    await act(async () => { pickBtn.click(); });
    await act(async () => { await flushAsync(); });

    expect(setActiveMulticaWorkspace).toHaveBeenCalledWith('ws-005');
    expect(container.textContent).toContain('Card B');
    expect(container.textContent).not.toContain('Card A');
    expect(getRemoteIssueBoard.mock.calls).toEqual([[null], [ws005.id]]);
    expect(getMulticaSettings).toHaveBeenCalledTimes(1);
  });

  // 强镜像：工作空间 picker 只有切换行为（无行内移除按钮）——移除在 multica 平台操作，
  // 由成员资格镜像自动清理本地绑定。
  it('has no per-workspace removal entry in the picker (strong mirror)', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004, ws005],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([]), 'ws-005': boardOf([]) },
    }));
    const { container } = await renderPage();

    expect(container.querySelector('[data-testid="ws-remove-ws-005"]')).toBeNull();
    expect(container.querySelector('[data-testid="ws-remove-ws-004"]')).toBeNull();
    // 切换行为保留。
    expect(container.querySelector('[data-testid="ws-pick-ws-005"]')).toBeTruthy();
  });

  it('renders the top toolbar only when connected (source lives in header, toolbar is gated)', async () => {
    // 来源下拉已上移页头（常驻）；顶部工具条（工作空间/过滤/搜索/刷新/账号）受 source + 连接态门控。
    getRemoteIssueBoard.mockResolvedValue(baseVm({ connected: false }));
    const { container: disconnectedContainer } = await renderPage();
    // 页头来源标签常驻（即便未连接）。
    expect(disconnectedContainer.textContent).toContain('remote.taskManagement.source.label');
    expect(disconnectedContainer.querySelector('[data-testid="remote-board-toolbar"]')).toBeNull();
    expect(disconnectedContainer.querySelector('button[aria-label="common.refresh"]')).toBeNull();

    // 已连接 → 顶部工具条渲染：含检索/过滤，刷新按钮出现；旧底部 footer 不再存在。
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([]) },
    }));
    const { container: connectedContainer } = await renderPage();
    const toolbar = connectedContainer.querySelector('[data-testid="remote-board-toolbar"]');
    expect(toolbar).not.toBeNull();
    expect(toolbar?.querySelector('[data-testid="task-search-input"]')).not.toBeNull();
    expect(toolbar?.querySelector('select')).not.toBeNull(); // 类型过滤（Select 桩为原生 select）
    expect(connectedContainer.querySelector('footer')).toBeNull(); // 底部工具条已移除
    expect(connectedContainer.querySelector('button[aria-label="common.refresh"]')).not.toBeNull();
  });

  // 穿模修复（内网三测反馈）：sticky 列头吸附在滚动区内容顶边、滚动裁剪在 padding box
  // 顶边——容器顶部 padding 会让卡片从列头上方穿出（只被遮一部分）。因此看板滚动容器
  // 只保留横向与底部 padding，顶部留白由吸顶 header 自带 pt 承担（配套契约见
  // remote-task-board 套件 sticky 用例）。
  it('keeps the board scroll container free of top padding so sticky headers cover the full lane', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([]) },
    }));
    const { container } = await renderPage();
    const scroller = container.querySelector('div.overflow-y-auto');
    expect(scroller).not.toBeNull();
    const cls = (scroller as HTMLElement).className;
    expect(cls).toContain('px-5');
    expect(cls).toContain('pb-5');
    expect(cls).toContain('xl:px-6');
    expect(cls).toContain('xl:pb-6');
    // 整面 padding（含顶部）不得回潮——那是卡片可穿的泳道来源。
    expect(cls.split(/\s+/)).not.toContain('p-5');
    expect(cls.split(/\s+/)).not.toContain('xl:p-6');
  });

  // 快捷跳转 multica 平台：顶部工具条（source==='multica' 门控）右侧组的 ExternalLink 按钮，
  // 点击用 settings VM 的 multicaAppUrl（平台 Web 前端地址）调 openExternalUrl。
  it('opens the multica platform (app_url) from the toolbar button when connected', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([]) },
    }));
    const { container } = await renderPage();

    const openBtn = container.querySelector('button[aria-label="remote.taskManagement.openPlatform"]') as HTMLButtonElement;
    expect(openBtn).toBeTruthy();
    await act(async () => { openBtn.click(); });

    expect(mocks.openExternalUrl).toHaveBeenCalledWith('https://app.example');
  });

  it('hides the platform button when app_url is not configured', async () => {
    getMulticaSettings.mockResolvedValue(baseSettings({ multicaAppUrl: null }));
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([]) },
    }));
    const { container } = await renderPage();

    expect(container.querySelector('button[aria-label="remote.taskManagement.openPlatform"]')).toBeNull();
  });

  it('prepares a queued task (read-only) — fetches requirement, prefills composer draft, then navigates to conversation-home', async () => {
    const onSelectRun = vi.fn();
    const onPrepareRemoteTask = vi.fn();
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-1', tasks: [task({ id: 'rt-1', title: 'Some task', status: 'queued' })] })]),
      },
    }));
    // 任务详情回填需求正文（pending 列表只有 thread_name，正文仅任务详情里有）+ 附件元数据（输入框可见性）。
    getRemoteTaskRequirement.mockResolvedValue({
      id: 'rt-1', issueRef: null, status: 'queued',
      workspaceId: 'ws-004', title: 'Some task', requirement: '远程任务需求正文', lastActivityAt: null,
      attachments: [{ id: 'att-1', filename: '多值测试样本.zip', contentType: 'application/zip' }],
    });
    const { container } = await renderPage(onSelectRun, onPrepareRemoteTask);

    const claimBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]') as HTMLButtonElement;
    expect(claimBtn).toBeTruthy();
    await act(async () => { claimBtn.click(); });
    await act(async () => { await flushAsync(); });

    // claim-at-send：点击只读取（任务仍 queued），预填正文 + 远程绑定（含附件元数据），落 conversation-home；发送时才 claim+start。
    expect(getRemoteTaskRequirement).toHaveBeenCalledWith('rt-1', 'ws-004');
    expect(draftMocks.prefill).toHaveBeenCalledWith('远程任务需求正文', {
      source: 'multica',
      remoteTaskId: 'rt-1',
      workspaceId: 'ws-004',
      title: 'Some task',
      attachments: [{ id: 'att-1', filename: '多值测试样本.zip', contentType: 'application/zip' }],
    });
    expect(onPrepareRemoteTask).toHaveBeenCalledWith();
    expect(onSelectRun).not.toHaveBeenCalled();
  });

  it('falls back to the task title when the requirement response has no body', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-1', tasks: [task({ id: 'rt-1', title: 'Issue title', status: 'queued' })] })]),
      },
    }));
    getRemoteTaskRequirement.mockResolvedValue({
      id: 'rt-1', issueRef: 'issue-1', status: 'queued',
      workspaceId: 'ws-004', title: 'Issue title', requirement: null, lastActivityAt: null,
      attachments: [],
    });
    const { container } = await renderPage();

    const claimBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]') as HTMLButtonElement;
    await act(async () => { claimBtn.click(); });
    await act(async () => { await flushAsync(); });

    expect(draftMocks.prefill).toHaveBeenCalledWith('Issue title', expect.objectContaining({ remoteTaskId: 'rt-1' }));
  });

  // 重新执行（issue 卡维度）：202 后直接重取看板（server pending 单一事实源，不做本地注入）。
  it('reruns the card\'s latest terminal task and re-fetches the board after 202', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-done', tasks: [task({ id: 'rt-done', title: 'Done', status: 'completed' })] })]),
      },
    }));
    rerunRemoteTask.mockResolvedValue('rt-new');
    const { container } = await renderPage();
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);

    const rerunBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]') as HTMLButtonElement;
    expect(rerunBtn).toBeTruthy();
    await act(async () => { rerunBtn.click(); });
    await act(async () => { await flushAsync(); });

    expect(rerunRemoteTask).toHaveBeenCalledWith('rt-done');
    // 202 后重取看板：新任务经服务端 pending 自然进板（按 id 去重由合并逻辑保证）。
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
  });

  it('shows the passthrough error (可重试) and keeps the board when rerun fails', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-done', tasks: [task({ id: 'rt-done', title: 'Done', status: 'completed' })] })]),
      },
    }));
    rerunRemoteTask.mockRejectedValue({ code: 'remote.network-failed', params: { message: 'HTTP 400: issue 已有 pending 任务' } });
    const { container } = await renderPage();

    const rerunBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]') as HTMLButtonElement;
    await act(async () => { rerunBtn.click(); });
    await act(async () => { await flushAsync(); });

    // 非 202 错误按错误码原样回显（displayAppError 桩 → mock-error），不重取看板。
    expect(container.textContent).toContain('mock-error');
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[data-testid="issue-i-done"]')).toBeTruthy();
  });

  it('manual refresh re-fetches the board without remounting', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([]) },
    }));
    const { container } = await renderPage();

    // 挂载拉取一次。
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);

    // 刷新按钮按 aria-label 定位（RotateCw 图标桩成 null，按钮在底部工具条）。
    const refreshBtn = container.querySelector('button[aria-label="common.refresh"]') as HTMLButtonElement;
    expect(refreshBtn).toBeTruthy();
    await act(async () => { refreshBtn.click(); });
    await act(async () => { await flushAsync(); });

    // 刷新触发再次拉取（count → 2），无需重进页面。
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
  });

  const populated = baseVm({ workspaces: [ws004], boardsByWorkspace: { 'ws-004': boardOf([]) } });
  const advance = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
  const focus = () => act(async () => { window.dispatchEvent(new Event('focus')); });

  it('does not repeat the initial board read when the app replays mount effects', async () => {
    getRemoteIssueBoard.mockResolvedValue(populated);
    const root = createRoot(document.createElement('div'));
    roots.push(root);
    await act(async () => {
      root.render(<StrictMode><RemoteTaskManagementPage onSelectRun={vi.fn()} onPrepareRemoteTask={vi.fn()} /></StrictMode>);
    });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    expect(mocks.requestMulticaWorkspaceSync).toHaveBeenCalledTimes(1);
  });

  it('reads only the board on each visible 10s tick, independently of workspace sync', async () => {
    vi.useFakeTimers();
    getRemoteIssueBoard.mockResolvedValue(populated);
    mocks.requestMulticaWorkspaceSync.mockRejectedValue(new Error('temporarily unavailable'));
    await renderPage();
    await advance(9_999);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    await advance(1);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    await advance(10_000);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(3);
    expect(mocks.requestMulticaWorkspaceSync).toHaveBeenCalledTimes(3);
    expect(getMulticaSettings).toHaveBeenCalledTimes(1);
  });

  it('does not wait for unrelated settings, previous workspace, or preference persistence on switch', async () => {
    vi.useFakeTimers();
    const scope = { workspaces: [ws004, ws005], lastActiveWorkspaceId: ws004.id };
    const first = baseVm({ ...scope, boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title: 'Card A' })]) } });
    const second = baseVm({ ...scope, boardsByWorkspace: { [ws005.id]: boardOf([issueCard({ title: 'Card B' })]) } });
    let finishOld!: (vm: RemoteIssueBoardVm) => void;
    let finishNew!: (vm: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockResolvedValueOnce(first)
      .mockReturnValueOnce(new Promise(resolve => { finishOld = resolve; }))
      .mockReturnValueOnce(new Promise(resolve => { finishNew = resolve; })).mockResolvedValue(second);
    getMulticaSettings.mockReturnValueOnce(new Promise(() => {}));
    setActiveMulticaWorkspace.mockReturnValueOnce(new Promise(() => {}));
    const { container } = await renderPage();
    await advance(10_000);
    expect(getRemoteIssueBoard).toHaveBeenLastCalledWith(ws004.id);
    await act(async () => { container.querySelector<HTMLButtonElement>('[data-testid="ws-pick-ws-005"]')!.click(); });
    expect(getRemoteIssueBoard).toHaveBeenLastCalledWith(ws005.id);
    expect(container.textContent).not.toContain('Card A');
    expect(container.textContent).not.toContain('remote.taskManagement.syncUnavailable');
    await act(async () => { finishNew(second); finishOld(first); });
    expect(container.textContent).toContain('Card B');
    await advance(10_000);
    expect(getRemoteIssueBoard.mock.calls).toEqual([[null], [ws004.id], [ws005.id], [ws005.id]]);
    expect(getMulticaSettings).toHaveBeenCalledTimes(1);
  });

  it('offers the independent workspace picker before the default board completes', async () => {
    const scope = { workspaces: [ws004, ws005], lastActiveWorkspaceId: ws004.id };
    getMulticaSettings.mockResolvedValue(baseSettings({ ...scope, bindingGeneration: 0 }));
    let finish!: (vm: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }))
      .mockResolvedValue(baseVm({ ...scope, boardsByWorkspace: { [ws005.id]: boardOf([issueCard({ title: 'Picked B' })]) } }));
    const { container } = await renderPage();
    const pick = container.querySelector<HTMLButtonElement>('[data-testid="ws-pick-ws-005"]');
    expect(pick).not.toBeNull();
    await act(async () => { pick!.click(); });
    expect(getRemoteIssueBoard.mock.calls).toEqual([[null], [ws005.id]]);
    await act(async () => { finish(baseVm(scope)); });
    expect(container.textContent).toContain('Picked B');
  });

  it('replays one hidden membership change even without a previously visible board', async () => {
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    getRemoteIssueBoard.mockResolvedValueOnce(baseVm()).mockResolvedValue(populated);
    const { container } = await renderPage();
    getMulticaSettings.mockResolvedValue(baseSettings({ workspaces: [ws004] }));
    visibility.mockReturnValue('hidden');
    await act(async () => { subscribeRemoteSourceSettingsUpdates.mock.calls[0][0](); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    expect(container.querySelector('[data-testid="board"]')).not.toBeNull();
  });

  it('does not consume a hidden membership invalidation with an old pending empty read', async () => {
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    let oldEmpty!: (vm: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise(resolve => { oldEmpty = resolve; })).mockResolvedValue(populated);
    getMulticaSettings.mockResolvedValueOnce(baseSettings()).mockResolvedValue(baseSettings({ workspaces: [ws004] }));
    const { container } = await renderPage();
    visibility.mockReturnValue('hidden');
    await act(async () => { subscribeRemoteSourceSettingsUpdates.mock.calls[0][0](); });
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    await act(async () => { oldEmpty(baseVm()); });
    expect(getRemoteIssueBoard.mock.calls).toEqual([[null], [ws004.id]]);
    expect(container.querySelector('[data-testid="board"]')).not.toBeNull();
  });

  it('evicts a removed membership and its actions while its same-binding board read is still pending', async () => {
    let finishA!: (vm: RemoteIssueBoardVm) => void;
    let finishB!: (vm: RemoteIssueBoardVm) => void;
    const a = baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([], [task({ title: 'Removed A' })]) } });
    const b = baseVm({ workspaces: [ws005], boardsByWorkspace: { [ws005.id]: boardOf([issueCard({ title: 'Authorized B' })]) } });
    getMulticaSettings.mockResolvedValueOnce(baseSettings({ workspaces: [ws004] })).mockResolvedValue(baseSettings({ workspaces: [ws005] }));
    getRemoteIssueBoard.mockResolvedValueOnce(a).mockReturnValueOnce(new Promise(resolve => { finishA = resolve; })).mockReturnValueOnce(new Promise(resolve => { finishB = resolve; }));
    const { container } = await renderPage();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    await act(async () => { subscribeRemoteSourceSettingsUpdates.mock.calls[0][0](); });
    expect(container.querySelector('[data-testid="ws-pick-ws-005"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="ws-pick-ws-004"]')).toBeNull();
    expect(container.textContent).not.toContain('Removed A');
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]')).toBeNull();
    expect(getRemoteIssueBoard.mock.calls).toEqual([[null], [ws004.id], [ws005.id]]);
    await act(async () => { finishB(b); finishA(a); });
    expect(container.textContent).toContain('Authorized B');
    expect(container.textContent).not.toContain('Removed A');
  });

  it('retires previous cards and flights when lightweight settings report a new binding with the same workspace ID', async () => {
    const card = (bindingGeneration: number, title: string) => baseVm({ bindingGeneration, workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title })]) } });
    let finishOld!: (board: RemoteIssueBoardVm) => void;
    let finishNew!: (board: RemoteIssueBoardVm) => void;
    getMulticaSettings.mockResolvedValueOnce(baseSettings({ bindingGeneration: 1, workspaces: [ws004] }))
      .mockResolvedValue(baseSettings({ bindingGeneration: 2, workspaces: [ws004], connectedAccount: { name: 'New owner' } }));
    getRemoteIssueBoard.mockResolvedValueOnce(card(1, 'Previous account card'))
      .mockReturnValueOnce(new Promise(resolve => { finishOld = resolve; }))
      .mockReturnValueOnce(new Promise(resolve => { finishNew = resolve; }));
    const { container } = await renderPage();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    await act(async () => { subscribeRemoteSourceSettingsUpdates.mock.calls[0][0](); });
    expect(container.textContent).not.toContain('Previous account card');
    await act(async () => { finishOld(card(1, 'Late old card')); });
    expect(container.textContent).not.toContain('Late old card');
    await act(async () => { finishNew(card(2, 'Replacement card')); });
    expect(container.textContent).toContain('Replacement card');
  });

  it('does not open a previous connection’s task when its delayed details arrive after a rebind', async () => {
    let complete!: (value: RemoteTaskVm) => void;
    getRemoteTaskRequirement.mockReturnValueOnce(new Promise(resolve => { complete = resolve; }));
    getMulticaSettings.mockResolvedValueOnce(baseSettings()).mockResolvedValue(baseSettings({ bindingGeneration: 1, workspaces: [ws004] }));
    getRemoteIssueBoard.mockResolvedValueOnce(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([], [task()]) } }))
      .mockResolvedValue({ ...populated, bindingGeneration: 1 });
    const navigate = vi.fn();
    const { container } = await renderPage(vi.fn(), navigate);
    await act(async () => { container.querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]')!.click(); });
    await act(async () => { subscribeRemoteSourceSettingsUpdates.mock.calls[0][0](); });
    await act(async () => { complete(task()); });
    expect(navigate).not.toHaveBeenCalled();
    expect(draftMocks.prefill).not.toHaveBeenCalled();
  });

  it('retains last complete pending cards through partial results and then accepts a successful empty board', async () => {
    const vm = (board: RemoteWorkspaceBoardVm) => baseVm({workspaces: [ws004], boardsByWorkspace: { [ws004.id]: board } });
    getRemoteIssueBoard.mockResolvedValueOnce(vm(boardOf([issueCard({ title: 'Last pending' })])))
      .mockResolvedValueOnce(vm({ ...boardOf([]), syncComplete: false })).mockResolvedValueOnce(vm(boardOf([])));
    const { container } = await renderPage();
    const refresh = () => act(async () => { container.querySelector<HTMLButtonElement>('button[aria-label="common.refresh"]')!.click(); });
    await refresh();
    expect(container.textContent).toContain('Last pending');
    expect(container.querySelector('[data-testid="remote-board-sync-degraded"]')).not.toBeNull();
    await refresh();
    expect(container.textContent).not.toContain('Last pending');
    expect(container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeNull();
    expect(container.querySelector('[data-testid="board"]')).not.toBeNull();
  });

  it('refreshes immediately on focus and coalesces a burst and the adjacent timer tick', async () => {
    vi.useFakeTimers();
    getRemoteIssueBoard.mockResolvedValue(populated);
    await renderPage();
    await advance(9_900);
    await focus();
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    for (let i = 0; i < 4; i++) await focus();
    await advance(100);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    expect(mocks.requestMulticaWorkspaceSync).toHaveBeenCalledTimes(2);
    await advance(10_000);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(3);
  });

  it('coalesces manual and settings invalidation into one trailing read during a slow task event', async () => {
    getMulticaSettings.mockResolvedValue(baseSettings({ workspaces: [ws004] }));
    getRemoteIssueBoard.mockResolvedValue(populated);
    const { container } = await renderPage();
    let finishRead!: (board: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise((resolve) => { finishRead = resolve; }));
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="common.refresh"]')!.click();
      subscribeRemoteSourceSettingsUpdates.mock.calls[0][0]();
    });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2); // mount + slow read
    await act(async () => { finishRead(populated); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(3); // one trailing read
  });

  it('shares an in-flight poll with focus and preserves a follow-up read for real changes', async () => {
    vi.useFakeTimers();
    getMulticaSettings.mockResolvedValue(baseSettings({ workspaces: [ws004] }));
    getRemoteIssueBoard.mockResolvedValue(populated);
    await renderPage();
    let finishPoll!: (board: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise((resolve) => { finishPoll = resolve; }));
    await advance(10_000);
    await advance(2_000);
    await focus();
    await act(async () => {
      subscribeRemoteSourceSettingsUpdates.mock.calls[0][0]();
      subscribeRemoteTaskUpdates.mock.calls[0][0]();
    });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    await act(async () => { finishPoll(populated); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(3);
    expect(getMulticaSettings).toHaveBeenCalledTimes(2);
  });

  it.each([false, true])('coalesces an old visible flight but preserves genuine hidden invalidation=%s', async (changed) => {
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    getRemoteIssueBoard.mockResolvedValue(populated);
    await renderPage();
    let finish!: (value: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    visibility.mockReturnValue('hidden');
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'));
      if (changed) {
        subscribeRemoteTaskUpdates.mock.calls[0][0]();
        subscribeRemoteTaskUpdates.mock.calls[0][0]();
      }
    });
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    await act(async () => { finish(populated); });
    expect(getRemoteIssueBoard.mock.calls).toEqual(changed ? [[null], [ws004.id], [ws004.id]] : [[null], [ws004.id]]);
  });

  it('requests discovery for an empty membership without polling the board; a settings event reveals the first workspace', async () => {
    vi.useFakeTimers();
    getRemoteIssueBoard.mockResolvedValue(baseVm());
    const { container } = await renderPage();
    getMulticaSettings.mockResolvedValue(baseSettings({ workspaces: [ws004] }));
    await advance(10_000);
    await advance(2_000);
    await focus();
    expect(mocks.requestMulticaWorkspaceSync).toHaveBeenCalledTimes(3);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    expect(getMulticaSettings).toHaveBeenCalledTimes(1);
    getRemoteIssueBoard.mockResolvedValue(populated);
    await act(async () => { subscribeRemoteSourceSettingsUpdates.mock.calls[0][0](); });
    expect(container.querySelector('[data-testid="board"]')).not.toBeNull();
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    await advance(10_000);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(3);
  });

  it('skips hidden ticks and focus, then refreshes once when visible and focused again', async () => {
    vi.useFakeTimers();
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    getRemoteIssueBoard.mockResolvedValue(populated);
    await renderPage();
    await advance(30_000);
    await focus();
    expect(mocks.requestMulticaWorkspaceSync).not.toHaveBeenCalled();
    expect(getRemoteIssueBoard).not.toHaveBeenCalled();
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    await focus();
    expect(mocks.requestMulticaWorkspaceSync).toHaveBeenCalledTimes(1);
    expect(getRemoteIssueBoard.mock.calls).toEqual([[null]]);
    visibility.mockReturnValue('hidden');
    await advance(20_000);
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    await focus();
    expect(getRemoteIssueBoard.mock.calls).toEqual([[null], [ws004.id]]);
  });

  it('refreshes the selected board after even a short hide without repeating the membership demand', async () => {
    vi.useFakeTimers();
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    getRemoteIssueBoard.mockResolvedValue(populated);
    await renderPage();
    visibility.mockReturnValue('hidden');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    await advance(50);
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    await focus();
    expect(getRemoteIssueBoard.mock.calls).toEqual([[null], [ws004.id]]);
    expect(mocks.requestMulticaWorkspaceSync).toHaveBeenCalledTimes(1);
  });

  it.each([{ connected: false }, { authInvalidated: true }])('skips tick and focus when %j', async (state) => {
    vi.useFakeTimers();
    getRemoteIssueBoard.mockResolvedValue({ ...populated, ...state });
    await renderPage();
    await advance(30_000);
    await focus();
    expect(mocks.requestMulticaWorkspaceSync).not.toHaveBeenCalled();
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
  });

  it('filters the board by card issue kind and restores the full list on "all"', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([
          issueCard({ issueId: 'i-dev', kind: 'dev', tasks: [task({ id: 'rt-dev', status: 'queued' })] }),
          issueCard({ issueId: 'i-test', kind: 'test', tasks: [task({ id: 'rt-test', status: 'queued' })] }),
          issueCard({ issueId: 'i-general', kind: 'general', tasks: [task({ id: 'rt-general', status: 'queued' })] }),
        ]),
      },
    }));
    const { container } = await renderPage();

    // 定位类型过滤器：两个 Select 里唯一选项集为 all/dev/test 的那个（另一个是任务来源）。
    const filterSelect = Array.from(container.querySelectorAll('select')).find(
      (s) => Array.from(s.options).map((o) => o.value).join(',') === 'all,dev,test',
    ) as HTMLSelectElement;
    expect(filterSelect).toBeTruthy();

    // 默认 all：三类卡都在。
    expect(container.querySelector('[data-testid="issue-i-dev"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-test"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-general"]')).toBeTruthy();

    // 切到 dev：只剩 dev（test/general 被过滤掉）。
    await act(async () => {
      filterSelect.value = 'dev';
      filterSelect.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(container.querySelector('[data-testid="issue-i-dev"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-test"]')).toBeNull();
    expect(container.querySelector('[data-testid="issue-i-general"]')).toBeNull();

    // 切到 test：只剩 test。
    await act(async () => {
      filterSelect.value = 'test';
      filterSelect.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(container.querySelector('[data-testid="issue-i-dev"]')).toBeNull();
    expect(container.querySelector('[data-testid="issue-i-test"]')).toBeTruthy();

    // 切回 all：完整列表恢复（过滤不改动数据源，仅影响投影）。
    await act(async () => {
      filterSelect.value = 'all';
      filterSelect.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(container.querySelector('[data-testid="issue-i-dev"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-test"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-general"]')).toBeTruthy();
    // 过滤纯客户端：不产生额外拉取。
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
  });

  it('hides the issue-kind filter when no workspace is connected', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [],
      lastActiveWorkspaceId: null,
      boardsByWorkspace: {},
    }));
    const { container } = await renderPage();

    const filterSelect = Array.from(container.querySelectorAll('select')).find(
      (s) => Array.from(s.options).map((o) => o.value).join(',') === 'all,dev,test',
    );
    expect(filterSelect).toBeUndefined();
  });

  // 卡片检索：匹配 issue 标题 / issue key / 卡内 task 标题；与类型筛选可组合；清空恢复。
  it('filters cards by search (issue title / issue key / task title), composes with the kind filter and restores on clear', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([
          issueCard({ issueId: 'i-1', issueKey: 'PAY-101', title: '支付模块重构', kind: 'dev', tasks: [task({ id: 'rt-1', status: 'queued' })] }),
          issueCard({ issueId: 'i-2', issueKey: 'GB-202', title: 'Regression suite', kind: 'test', tasks: [task({ id: 'rt-2', status: 'queued', title: 'PAYMENT regression test' })] }),
          issueCard({ issueId: 'i-3', issueKey: 'GB-203', title: '登录页修复', kind: 'bug', tasks: [task({ id: 'rt-3', status: 'queued' })] }),
        ]),
      },
    }));
    const { container } = await renderPage();

    const searchInput = container.querySelector('[data-testid="task-search-input"]') as HTMLInputElement;
    expect(searchInput).toBeTruthy();

    // 受控 input 赋值走原生 setter（绕过 React value tracker，仓库既有测试模式）。
    const type = async (value: string) => {
      await act(async () => {
        const valueSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        valueSetter.call(searchInput, value);
        searchInput.dispatchEvent(new Event('input', { bubbles: true }));
      });
    };

    // 大小写不敏感子串（拉丁）：'payment' 命中卡内 task 标题（i-2）。
    await type('payment');
    expect(container.querySelector('[data-testid="issue-i-1"]')).toBeNull();
    expect(container.querySelector('[data-testid="issue-i-2"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-3"]')).toBeNull();

    // 中文子串命中 issue 标题：'支付' 只命中 i-1。
    await type('支付');
    expect(container.querySelector('[data-testid="issue-i-1"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-2"]')).toBeNull();

    // issue key 检索：'GB-203' 命中 i-3。
    await type('gb-203');
    expect(container.querySelector('[data-testid="issue-i-3"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-1"]')).toBeNull();

    // 与类型筛选组合（类型 ∩ 检索）：搜索 'payment' + 类型 dev → 空板（i-2 是 test）。
    const filterSelect = Array.from(container.querySelectorAll('select')).find(
      (s) => Array.from(s.options).map((o) => o.value).join(',') === 'all,dev,test',
    ) as HTMLSelectElement;
    await type('payment');
    await act(async () => {
      filterSelect.value = 'dev';
      filterSelect.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(container.querySelector('[data-testid="issue-i-1"]')).toBeNull();
    expect(container.querySelector('[data-testid="issue-i-2"]')).toBeNull();

    // 清空搜索：恢复类型筛选下的全量 dev 卡（搜索不清类型筛选，两者独立）。
    await type('');
    expect(container.querySelector('[data-testid="issue-i-1"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-2"]')).toBeNull();
    expect(container.querySelector('[data-testid="issue-i-3"]')).toBeNull();

    // 纯客户端过滤：全程不产生额外拉取。
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
  });

  // 移出 issue 卡（全终态）：删除该 issue 下全部本地终态历史（真删除），卡片消失。
  it('removes an all-terminal card by deleting every terminal task\'s local history', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([
          issueCard({
            issueId: 'i-done', statusCategory: 'done',
            tasks: [
              task({ id: 'rt-done-1', status: 'completed' }),
              task({ id: 'rt-done-2', status: 'failed' }),
            ],
          }),
          issueCard({ issueId: 'i-live', statusCategory: 'todo', tasks: [task({ id: 'rt-q', status: 'queued' })] }),
        ]),
      },
    }));
    const { container } = await renderPage();
    expect(container.querySelector('[data-testid="issue-i-done"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="issue-i-live"]')).toBeTruthy();

    await act(async () => {
      (container.querySelector('[data-testid="issue-i-done"] button[aria-label="conversation.sidebar.remoteTasks.removeTask"]') as HTMLButtonElement).click();
    });
    await act(async () => { await flushAsync(); });

    expect(mocks.removeRemoteCompletedIssueTasks.mock.calls).toEqual([
      [ws004.id, 'i-done', ['rt-done-1', 'rt-done-2']],
    ]);
    expect(mocks.removeRemoteCompletedTask).not.toHaveBeenCalled();
    expect(container.querySelector('[data-testid="issue-i-done"]')).toBeNull();
    expect(container.querySelector('[data-testid="issue-i-live"]')).toBeTruthy();
  });

  it.each(['commit', 'reject'] as const)('settles the whole original card after switching workspaces (%s)', async (outcome) => {
    vi.useFakeTimers(); // Workspace switches and deferred responses, not poll ticks, drive this timeline.
    const targets = ['rt-1', 'rt-2'];
    const remaining = new Set(targets);
    let settle!: () => void;
    const gate = new Promise<void>((resolve) => { settle = resolve; });
    const remove = async (ids: string[]) => {
      await gate;
      if (outcome === 'reject') throw new Error('write failed');
      ids.forEach(id => remaining.delete(id));
    };
    mocks.removeRemoteCompletedTask.mockImplementation((id: string) => remove([id]));
    mocks.removeRemoteCompletedIssueTasks.mockImplementation((_workspace: string, _issue: string, ids: string[]) => remove(ids));
    getRemoteTaskRequirement.mockReturnValueOnce(new Promise(() => {}));
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004, ws005], lastActiveWorkspaceId: ws004.id,
      boardsByWorkspace: {
        [ws004.id]: boardOf([issueCard({ issueId: 'shared', tasks: targets.map(id => task({ id, status: 'completed' })) })]),
        [ws005.id]: boardOf([issueCard({ issueId: 'shared', title: 'Other workspace', tasks: [task({ id: 'new-work', workspaceId: ws005.id })] })]),
      },
    }));
    const { container } = await renderPage();
    const click = (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
    await click('[data-testid="issue-shared"] button[aria-label$="removeTask"]');
    await click('[data-testid="ws-pick-ws-005"]');
    expect(container.textContent).toContain('Other workspace');
    if (outcome === 'commit') {
      // A new visit to A may already contain a newer task on the same card. The old
      // success must not hide that card just because its workspace and issue still match.
      getRemoteIssueBoard.mockResolvedValueOnce(baseVm({
        workspaces: [ws004, ws005], lastActiveWorkspaceId: ws004.id,
        boardsByWorkspace: { [ws004.id]: boardOf([issueCard({
          issueId: 'shared', title: 'New task on original issue', tasks: [task({ id: 'new-work' })],
        })]) },
      }));
      await click('[data-testid="ws-pick-ws-004"]');
    }
    await click('[data-testid="issue-shared"] button[aria-label$="executeTask"]');
    await act(async () => { settle(); await flushAsync(); });

    expect([...remaining]).toEqual(outcome === 'commit' ? [] : targets);
    expect(mocks.removeRemoteCompletedIssueTasks.mock.calls).toEqual([[ws004.id, 'shared', targets]]);
    expect(container.textContent).toContain(outcome === 'commit' ? 'New task on original issue' : 'Other workspace');
    expect(container.textContent).not.toContain('mock-error');
    expect(container.querySelector('[data-hidden-busy-key="new-work"]')).not.toBeNull();
  });

  it('keeps a new queued task on the issue when terminal removal settles after a same-workspace refresh', async () => {
    vi.useFakeTimers();
    const old = task({ id: 'old', status: 'completed' });
    const queued = task({ id: 'new', status: 'queued' });
    const snapshot = (title: string, tasks: RemoteTaskVm[]) => baseVm({
      workspaces: [ws004], lastActiveWorkspaceId: ws004.id,
      boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ issueId: 'i', title, tasks })]) },
    });
    let commit!: () => void;
    let publish!: (board: RemoteIssueBoardVm) => void;
    mocks.removeRemoteCompletedIssueTasks.mockReturnValueOnce(new Promise<void>(resolve => { commit = resolve; }));
    getRemoteIssueBoard
      .mockResolvedValueOnce(snapshot('Original', [old]))
      .mockResolvedValueOnce(snapshot('Old aggregate', [queued, old]))
      .mockReturnValueOnce(new Promise(resolve => { publish = resolve; }));
    const { container } = await renderPage();
    const click = (selector: string) => act(async () => { container.querySelector<HTMLButtonElement>(selector)!.click(); });
    const queuedAction = () => container.querySelector('[data-testid="issue-i"] button[aria-label$="executeTask"]');
    await click('[data-testid="issue-i"] button[aria-label$="removeTask"]');
    await click('button[aria-label="common.refresh"]');
    expect(queuedAction()).not.toBeNull();
    await act(async () => { commit(); });
    expect(queuedAction()).not.toBeNull();
    await act(async () => { publish(snapshot('Updated aggregate', [queued])); });
    expect(queuedAction()).not.toBeNull();
    expect(container.querySelector('[data-testid="issue-i"] button[aria-label$="rerunTask"]')).toBeNull();
    expect(container.textContent).toContain('Updated aggregate');
    expect(mocks.removeRemoteCompletedIssueTasks.mock.calls).toEqual([[ws004.id, 'i', ['old']]]);
  });

  it.each(['old', 'fresh', 'mixed'] as const)('reconciles a %s in-flight response without redundant reads', async snapshot => {
    vi.useFakeTimers();
    const old = task({ id: 'old', status: 'completed' });
    const fresh = task({ id: 'fresh', status: 'queued' });
    const board = (tasks: RemoteTaskVm[]) => baseVm({ workspaces: [ws004], lastActiveWorkspaceId: ws004.id,
      boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ issueId: 'i', tasks })]) },
    });
    let commit!: () => void;
    let finishRead!: (board: RemoteIssueBoardVm) => void;
    mocks.removeRemoteCompletedIssueTasks.mockReturnValueOnce(new Promise<void>(resolve => { commit = resolve; }));
    // Only a mixed response should consume the optional authoritative follow-up.
    getRemoteIssueBoard.mockResolvedValueOnce(board([old]))
      .mockReturnValueOnce(new Promise(resolve => { finishRead = resolve; }))
      .mockResolvedValueOnce(board([fresh]));
    const { container } = await renderPage();
    await act(async () => { container.querySelector<HTMLButtonElement>('[data-testid="issue-i"] button[aria-label$="removeTask"]')!.click(); });
    await act(async () => { container.querySelector<HTMLButtonElement>('button[aria-label="common.refresh"]')!.click(); });
    await act(async () => { commit(); });
    expect(container.querySelector('[data-testid="issue-i"]')).toBeNull();
    await act(async () => { finishRead(board(snapshot === 'old' ? [old] : snapshot === 'fresh' ? [fresh] : [fresh, old])); });
    expect(container.querySelector('[data-testid="issue-i"] button[aria-label$="rerunTask"]')).toBeNull();
    expect(!!container.querySelector('[data-testid="issue-i"] button[aria-label$="executeTask"]')).toBe(snapshot !== 'old');
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(snapshot === 'mixed' ? 3 : 2);
  });

  // 移出 issue 卡（含 active task）：纯视图过滤——不删本地历史、不调删除 API；刷新恢复。
  it('removes an active card as pure view filtering and restores it after a successful refresh', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-q', statusCategory: 'todo', tasks: [task({ id: 'rt-q', status: 'queued' })] })]),
      },
    }));
    const { container } = await renderPage();

    await act(async () => {
      (container.querySelector('[data-testid="issue-i-q"] button[aria-label="conversation.sidebar.remoteTasks.removeTask"]') as HTMLButtonElement).click();
    });
    await act(async () => { await flushAsync(); });
    expect(container.querySelector('[data-testid="issue-i-q"]')).toBeNull();
    // active 行每次从服务端/内存重建：不删本地历史、不调任何删除 API。
    expect(mocks.removeRemoteCompletedTask).not.toHaveBeenCalled();
    expect(mocks.removeRemoteCompletedIssueTasks).not.toHaveBeenCalled();

    // 手动刷新 → 重新拉取成功 → 移出集合清空，卡随服务端数据回到看板（服务端真源）。
    const refreshBtn = container.querySelector('button[aria-label="common.refresh"]') as HTMLButtonElement;
    await act(async () => { refreshBtn.click(); });
    await act(async () => { await flushAsync(); });

    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    expect(container.querySelector('[data-testid="issue-i-q"]')).toBeTruthy();
  });

  // 移出混合卡（active + 终态，设计 §7.2「含 active task → 仅当前视图隐藏」）：不删任何
  // 本地终态历史（终态行的回看/徽标保留），卡片纯视图过滤消失。
  it('removes a mixed card (active + terminal) as pure view filtering without deleting history', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({
          issueId: 'i-mix',
          statusCategory: 'in_progress',
          tasks: [task({ id: 'rt-run', status: 'running' }), task({ id: 'rt-done', status: 'completed' })],
        })]),
      },
    }));
    const { container } = await renderPage();

    await act(async () => {
      (container.querySelector('[data-testid="issue-i-mix"] button[aria-label="conversation.sidebar.remoteTasks.removeTask"]') as HTMLButtonElement).click();
    });
    await act(async () => { await flushAsync(); });

    expect(mocks.removeRemoteCompletedTask).not.toHaveBeenCalled();
    expect(mocks.removeRemoteCompletedIssueTasks).not.toHaveBeenCalled();
    expect(container.querySelector('[data-testid="issue-i-mix"]')).toBeNull();
  });

  // 降级轮的移出集合按工作空间生效：选定空间本轮保留旧快照（无新鲜数据）时，被移出的卡
  // 不从旧快照复活；下一轮新鲜数据到达才恢复。降级提示跟随选定空间（保留即提示）。
  it('keeps view-removed cards hidden while the selected workspace retains a stale snapshot', async () => {
    const freshBoard = boardOf([issueCard({ issueId: 'i-q', statusCategory: 'todo', tasks: [task({ id: 'rt-q', status: 'queued' })] })]);
    const fresh = baseVm({
      workspaces: [ws004, ws005],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': freshBoard, 'ws-005': boardOf([issueCard({ issueId: 'i-5' })]) },
    });
    // ws-004 本轮同步失败（板缺席、仍绑定）；ws-005 新鲜——fetch 整体成功。
    const ws004Retained = baseVm({
      workspaces: [ws004, ws005],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-005': boardOf([issueCard({ issueId: 'i-5' })]) },
    });
    getRemoteIssueBoard.mockResolvedValueOnce(fresh).mockResolvedValueOnce(ws004Retained);
    const { container } = await renderPage();

    const removeCard = async () => {
      await act(async () => {
        (container.querySelector('[data-testid="issue-i-q"] button[aria-label="conversation.sidebar.remoteTasks.removeTask"]') as HTMLButtonElement).click();
      });
      await act(async () => { await flushAsync(); });
    };
    await removeCard();
    expect(container.querySelector('[data-testid="issue-i-q"]')).toBeNull();

    // 刷新 → ws-004 保留旧快照（无新鲜数据）：卡保持隐藏，且当前视图提示「状态同步暂不可用」。
    const refreshBtn = container.querySelector('button[aria-label="common.refresh"]') as HTMLButtonElement;
    await act(async () => { refreshBtn.click(); });
    await act(async () => { await flushAsync(); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    expect(container.querySelector('[data-testid="issue-i-q"]')).toBeNull();
    expect(container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeTruthy();
  });

  // 降级提示跟随选定工作空间（设计 §7.3「板面保留上一轮」）：他空间保留快照不出现在
  // 当前新鲜视图的板面上——全局降级会把健康板误标为暂不可用。
  it('scopes the sync-degraded notice to the selected workspace', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004, ws005],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: { 'ws-004': boardOf([issueCard({ issueId: 'i-4' })]) },
    }));
    const { container } = await renderPage();

    expect(container.querySelector('[data-testid="issue-i-4"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeNull();
  });

  // 移出直接任务（原语义）：终态行真删本地历史；无 rerun 入口。
  it('removes a terminal direct task by deleting its local history entry', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf(
          [],
          [
            task({ id: 'rt-d-q', status: 'queued', title: 'DirectQueued' }),
            task({ id: 'rt-d-done', status: 'completed', title: 'DirectDone' }),
          ],
        ),
      },
    }));
    const { container } = await renderPage();

    await act(async () => {
      (container.querySelector('[data-testid="task-rt-d-done"] button[aria-label="conversation.sidebar.remoteTasks.removeTask"]') as HTMLButtonElement).click();
    });
    await act(async () => { await flushAsync(); });

    expect(mocks.removeRemoteCompletedTask.mock.calls).toEqual([['rt-d-done']]);
    expect(mocks.removeRemoteCompletedIssueTasks).not.toHaveBeenCalled();
    expect(container.querySelector('[data-testid="task-rt-d-done"]')).toBeNull();
    expect(container.querySelector('[data-testid="task-rt-d-q"]')).toBeTruthy();
  });
});

// 快照合并纯函数（设计 §3.5-4 同步失败保留语义）：接口层不变量。
describe('mergeBoardSnapshot', () => {
  const boardA = boardOf([issueCard({ issueId: 'i-a' })]);
  const boardB = boardOf([issueCard({ issueId: 'i-b' })]);
  const ws1 = { id: 'ws-1', name: '1', slug: 'ws-1', provider: 'claude-acp' };
  const ws2 = { id: 'ws-2', name: '2', slug: 'ws-2', provider: 'claude-acp' };

  it('returns the next board unchanged when every previous workspace is still present (no retention)', () => {
    const previous = baseVm({ workspaces: [ws1], boardsByWorkspace: { 'ws-1': boardA } });
    const next = baseVm({ workspaces: [ws1], boardsByWorkspace: { 'ws-1': boardB } });
    const merged = mergeBoardSnapshot(previous, next);
    expect(merged.retainedWorkspaceIds).toEqual([]);
    expect(merged.board.boardsByWorkspace['ws-1']).toBe(boardB);
    expect(Object.keys(merged.board.boardsByWorkspace)).toEqual(['ws-1']);
  });

  it('retains the previous snapshot for still-bound workspaces absent from the next board', () => {
    const boardC = boardOf([issueCard({ issueId: 'i-c' })]);
    const previous = baseVm({ workspaces: [ws1, ws2], boardsByWorkspace: { 'ws-1': boardA, 'ws-2': boardC } });
    const next = baseVm({ workspaces: [ws1, ws2], boardsByWorkspace: { 'ws-1': boardB } });
    const merged = mergeBoardSnapshot(previous, next);
    expect(merged.retainedWorkspaceIds).toEqual(['ws-2']);
    // 出席空间整表替换（新数据），缺席空间保留上一轮成功快照（不降级、不淘汰）。
    expect(merged.board.boardsByWorkspace['ws-1']).toBe(boardB);
    expect(merged.board.boardsByWorkspace['ws-2']).toBe(boardC);
  });

  it('drops (not retains) boards of workspaces unbound since the previous round', () => {
    // 解绑/换址后的旧板整表退场：不复活、不标记保留——否则降级提示永远关不掉。
    const previous = baseVm({ workspaces: [ws1, ws2], boardsByWorkspace: { 'ws-1': boardA, 'ws-2': boardB } });
    const next = baseVm({ workspaces: [ws1], boardsByWorkspace: { 'ws-1': boardA } });
    const merged = mergeBoardSnapshot(previous, next);
    expect(merged.retainedWorkspaceIds).toEqual([]);
    expect(merged.board.boardsByWorkspace['ws-2']).toBeUndefined();
    expect(Object.keys(merged.board.boardsByWorkspace)).toEqual(['ws-1']);
  });

  it('replaces wholesale (no retention) when the next board is disconnected', () => {
    const previous = baseVm({ workspaces: [ws1], boardsByWorkspace: { 'ws-1': boardA } });
    const next = baseVm({ connected: false, workspaces: [ws1], boardsByWorkspace: {} });
    const merged = mergeBoardSnapshot(previous, next);
    expect(merged.retainedWorkspaceIds).toEqual([]);
    expect(merged.board).toBe(next);
  });

  it('replaces wholesale (no retention) when the PAT is invalidated (M5-dg)', () => {
    // authInvalidated：数据不可能再新鲜，快照保留语义不适用——旧板整表退场，不进降级提示。
    const previous = baseVm({ workspaces: [ws1], boardsByWorkspace: { 'ws-1': boardA } });
    const next = baseVm({ workspaces: [ws1], authInvalidated: true, boardsByWorkspace: {} });
    const merged = mergeBoardSnapshot(previous, next);
    expect(merged.retainedWorkspaceIds).toEqual([]);
    expect(merged.board).toBe(next);
  });

  it('handles a null previous board (cold start) without retention', () => {
    const next = baseVm({ workspaces: [ws1], boardsByWorkspace: { 'ws-1': boardA } });
    const merged = mergeBoardSnapshot(null, next);
    expect(merged.retainedWorkspaceIds).toEqual([]);
    expect(merged.board.boardsByWorkspace['ws-1']).toBe(boardA);
  });

  it('does not let a previous extra workspace leak into an unrelated next board', () => {
    // next 已含 ws-2：previous 的 ws-2 不覆盖 next 的新数据。
    const previous = baseVm({ workspaces: [ws2], boardsByWorkspace: { 'ws-2': boardA } });
    const next = baseVm({ workspaces: [ws2], boardsByWorkspace: { 'ws-2': boardB } });
    const merged = mergeBoardSnapshot(previous, next);
    expect(merged.retainedWorkspaceIds).toEqual([]);
    expect(merged.board.boardsByWorkspace['ws-2']).toBe(boardB);
  });
});

// 类型过滤纯函数：接口层不变量（all 恒等 + dev/test 精确匹配 + 缺失/未知类型只归 all）。
describe('filterCardsByIssueKind', () => {
  const dev = issueCard({ issueId: 'd', kind: 'dev' });
  const test = issueCard({ issueId: 't', kind: 'test' });
  const bug = issueCard({ issueId: 'b', kind: 'bug' });
  const general = issueCard({ issueId: 'g', kind: 'general' });
  const missing = issueCard({ issueId: 'm', kind: null });
  const all = [dev, test, bug, general, missing];

  it('returns the same list for "all"', () => {
    expect(filterCardsByIssueKind(all, 'all')).toBe(all);
  });

  it('keeps only the matching kind for dev/test', () => {
    expect(filterCardsByIssueKind(all, 'dev')).toEqual([dev]);
    expect(filterCardsByIssueKind(all, 'test')).toEqual([test]);
  });

  it('treats bug/general/missing as non-dev and non-test', () => {
    expect(filterCardsByIssueKind([bug, general, missing], 'dev')).toEqual([]);
    expect(filterCardsByIssueKind([bug, general, missing], 'test')).toEqual([]);
  });

  it('handles the empty list', () => {
    expect(filterCardsByIssueKind([], 'dev')).toEqual([]);
  });
});

// 卡片检索纯函数：接口层不变量（空/空白查询恒等 + 大小写不敏感子串 + issue 标题/key/task 标题三路匹配）。
describe('filterCardsBySearch', () => {
  const cards = [
    issueCard({ issueId: '1', issueKey: 'PAY-101', title: '支付模块重构', tasks: [task({ id: 't1', title: 'impl' })] }),
    issueCard({ issueId: '2', issueKey: 'GB-202', title: '登录页修复', tasks: [task({ id: 't2', title: 'PAYMENT regression test' })] }),
    issueCard({ issueId: '3', issueKey: 'GB-203', title: 'Profile page', tasks: [task({ id: 't3', title: 'n/a' })] }),
  ];

  it('returns the same list reference for an empty or whitespace-only query', () => {
    expect(filterCardsBySearch(cards, '')).toBe(cards);
    expect(filterCardsBySearch(cards, '   ')).toBe(cards);
  });

  it('matches case-insensitively across issue title, issue key and task titles', () => {
    expect(filterCardsBySearch(cards, '支付')).toEqual([cards[0]]);
    expect(filterCardsBySearch(cards, 'payment')).toEqual([cards[1]]);
    expect(filterCardsBySearch(cards, 'pay-101')).toEqual([cards[0]]);
    expect(filterCardsBySearch(cards, '登录')).toEqual([cards[1]]);
    expect(filterCardsBySearch(cards, 'profile')).toEqual([cards[2]]);
  });

  it('matches a card via any task title inside it', () => {
    expect(filterCardsBySearch(cards, 'regression')).toEqual([cards[1]]);
  });

  it('handles a card with a null issue key', () => {
    const nullKey = [issueCard({ issueId: 'nk', issueKey: null, title: 'NoKey' })];
    expect(filterCardsBySearch(nullKey, 'nokey')).toEqual(nullKey);
    expect(filterCardsBySearch(nullKey, 'GB-')).toEqual([]);
  });

  it('returns an empty list when nothing matches', () => {
    expect(filterCardsBySearch(cards, '不存在的卡片')).toEqual([]);
    expect(filterCardsBySearch([], 'x')).toEqual([]);
  });
});
