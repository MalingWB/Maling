/** @vitest-environment jsdom */

import { act, StrictMode } from 'react';
import { ReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { createRoot } from 'react-dom/client';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// `t` 跨渲染稳定（容器多个回调/渲染依赖 [t]）；返回 key 本身便于断言。
const stableMocks = vi.hoisted(() => ({ realBoard: false, t: (key: string) => key }));
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: stableMocks.t }),
  initReactI18next: { type: '3rdParty', init: () => {} },
}));

vi.mock('@/i18n', () => ({ displayAppError: () => 'mock-error' }));

vi.mock('lucide-react', () => ({
  Play: () => null, RotateCcw: () => null, Trash2: () => null,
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
vi.mock('@/components/conversation/RemoteTaskBoard', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/components/conversation/RemoteTaskBoard')>();
  return { ...actual,
  RemoteTaskBoard: (props: React.ComponentProps<typeof actual.RemoteTaskBoard>) => stableMocks.realBoard
    ? <actual.RemoteTaskBoard {...props} /> : <StubBoard {...props} />,
  };
});

function StubBoard({ issues, directTasks, busyKey, issueStale, onPrepare, onRerun, onRemoveDirectTask }: React.ComponentProps<typeof import('@/components/conversation/RemoteTaskBoard').RemoteTaskBoard>) {
    return <div data-testid="board">
      {issueStale && <div data-testid="remote-board-sync-degraded" />}
      {issues?.map((card) => (
        <div key={card.issueId} data-testid={`issue-${card.issueId}`}>
          <span>{card.title}</span>
          {card.dpmsLinkPending && <span>DPMS</span>}
          <span data-task-order={card.tasks.map(task => task.id).join(',')} />
          {card.tasks.filter((t) => t.status === 'queued').map((t) => (
            <button key={`p-${t.id}`} aria-label="conversation.sidebar.remoteTasks.executeTask" onClick={() => onPrepare(t)} />
          ))}
          <button aria-label="conversation.sidebar.remoteTasks.rerunTask" onClick={() => onRerun(card.issueId)} />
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
    </div>;
}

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
  getRemoteExecutionSummary: vi.fn(),
  getRemoteExecutionHistory: vi.fn(),
  rerunRemoteIssue: vi.fn(),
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
  getRemoteExecutionSummary: mocks.getRemoteExecutionSummary,
  getRemoteExecutionHistory: mocks.getRemoteExecutionHistory,
  rerunRemoteIssue: mocks.rerunRemoteIssue,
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
import type { RemoteIssueBoardVm, RemoteIssueCard, RemoteIssueVm, RemoteTaskVm, RemoteWorkspaceBoardVm } from '@/types';

const noopUnlisten = () => {};
const {
  getRemoteIssueBoard,
  getMulticaSettings,
  getRemoteTaskRequirement,
  rerunRemoteIssue,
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
    dpmsLinkPending: false,
    ...overrides,
  };
}

function issueCard(overrides: Partial<RemoteIssueCard> = {}): RemoteIssueCard {
  return {
    issueId: 'issue-1',
    issueKey: 'GB-1',
    title: 'Issue',
    statusCategory: 'todo', status: 'todo', assigneeType: 'agent', assigneeName: null, position: 0,
    statusName: null,
    updatedAt: '2026-12-08T00:00:00Z',
    kind: null,
    tasks: [],
    dpmsLinkPending: false,
    ...overrides,
  };
}

function mockTasks(tasks: RemoteTaskVm[], generation = 0) {
  mocks.getRemoteExecutionSummary.mockImplementation(async workspaceId => ({ workspaceId, bindingGeneration: generation, tasks: tasks.filter(task => task.workspaceId === workspaceId), syncComplete: true }));
}

function boardOf(issues: RemoteIssueVm[]): RemoteWorkspaceBoardVm {
  return { syncComplete: true, issues };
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
  stableMocks.realBoard = false;
  vi.resetAllMocks();
  mocks.removeRemoteCompletedTask.mockResolvedValue(true);
  mocks.getRemoteExecutionSummary.mockImplementation(async workspaceId => ({ bindingGeneration: 0, workspaceId, tasks: [], syncComplete: true }));
  mocks.getRemoteExecutionHistory.mockImplementation(async workspaceId => ({ bindingGeneration: 0, workspaceId, tasks: [], syncComplete: true }));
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
  readOnly = false,
) {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  roots.push(root);
  await act(async () => {
    root.render(
      <ReadOnlyExperience.Provider value={readOnly}><RemoteTaskManagementPage
        onSelectRun={onSelectRun}
        onPrepareRemoteTask={onPrepareRemoteTask}
      /></ReadOnlyExperience.Provider>,
    );
  });
  // flush mount fetch（board + settings）+ 订阅 promise。
  await act(async () => { await flushAsync(); });
  return { container, onSelectRun, onPrepareRemoteTask };
}

describe('RemoteTaskManagementPage (container)', () => {
  it('publishes queued and rerun while history is pending and retains history on isolated failure', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([issueCard()]) } }));
    mockTasks([task({ title: 'Queued now' })]);
    getRemoteTaskRequirement.mockResolvedValue(task());
    let finish!: (value: unknown) => void;
    mocks.getRemoteExecutionHistory.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }))
      .mockRejectedValue(new Error('local history unavailable'));
    const { container, onPrepareRemoteTask } = await renderPage();
    expect(container.textContent).toContain('Queued now');
    expect(mocks.getRemoteExecutionHistory).toHaveBeenCalledWith(ws004.id);
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')!.click(); });
    expect(onPrepareRemoteTask).toHaveBeenCalledTimes(1);
    expect(getRemoteTaskRequirement).toHaveBeenCalledWith('rt-1', ws004.id, 0, null);
    expect(draftMocks.prefill).toHaveBeenCalledWith(expect.any(String), expect.objectContaining({ expectedIssueId: null }));
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')!.click(); });
    expect(rerunRemoteIssue).toHaveBeenCalledWith(ws004.id, 'issue-1', 0, expect.any(String));
    await act(async () => { finish({ workspaceId: ws004.id, bindingGeneration: 0, syncComplete: true, tasks: [task({ id: 'saved', status: 'completed', title: 'Saved history' })] }); });
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(container.textContent).toContain('Saved history');
    expect(container.textContent).toContain('remote.taskManagement.historyUnavailable');
    expect(container.textContent).not.toContain('remote.taskManagement.executionUnavailable');
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')!.click(); });
    expect(onPrepareRemoteTask).toHaveBeenCalledTimes(2);
  });

  it('keeps blank issue references in direct tasks and excludes historical DPMS flags from the current issue', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([issueCard()]) } }));
    const latest = task({ id: 'latest', status: 'completed', issueRef: 'issue-1', dpmsLinkPending: true });
    const older = { ...latest, id: 'older', dpmsLinkPending: false };
    const current = task({ id: 'active', issueRef: ' issue-1 ' });
    mockTasks([current, task({ id: 'blank', issueRef: '  ', title: 'Direct blank' })]);
    mocks.getRemoteExecutionHistory.mockResolvedValue({ workspaceId: ws004.id, bindingGeneration: 0, syncComplete: true, tasks: [latest, older] });
    const { container } = await renderPage();
    expect(container.textContent).toContain('Direct blank');
    const order = () => container.querySelector('[data-task-order]')!.getAttribute('data-task-order');
    expect(order()).toBe('active,latest,older');
    expect(container.textContent).not.toContain('DPMS');
    mockTasks([{ ...current, dpmsLinkPending: true }]);
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(container.textContent).toContain('DPMS');
    mocks.getRemoteExecutionSummary.mockResolvedValueOnce({ workspaceId: ws004.id, bindingGeneration: 0, syncComplete: false, tasks: [] });
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(container.textContent).not.toContain('DPMS'); // an old queued baseline is not current evidence either
    mockTasks([{ ...current, status: 'running', dpmsLinkPending: false }]); // story link confirmed
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(container.textContent).not.toContain('DPMS');
    mockTasks([]);
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(order()).toBe('latest,older');
    expect(container.textContent).not.toContain('DPMS');
  });

  it('reconciles its own POST exactly once, while other consumers still receive the broadcast', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([issueCard()]) } }));
    await renderPage();
    const { container } = await renderPage();
    rerunRemoteIssue.mockImplementation(async (_ws, _issue, _generation, origin) => {
      for (const [notify] of subscribeRemoteTaskUpdates.mock.calls) notify(origin);
      await flushAsync();
    });
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')!.click(); });
    expect(rerunRemoteIssue).toHaveBeenCalledTimes(1);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(4); // two mounts, one fresh board per consumer
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(4);
  });

  it('never publishes a late IPC result from the previous mount into the newly mounted page', async () => {
    const result = (title: string) => baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title })]) } });
    let finishOld!: (vm: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise(resolve => { finishOld = resolve; })).mockResolvedValue(result('Current card'));
    await renderPage();
    const oldSignal = getRemoteIssueBoard.mock.calls[0][1];
    await act(async () => { roots.pop()!.unmount(); });
    const { container } = await renderPage();
    expect(oldSignal?.aborted).toBe(true);
    await act(async () => { finishOld(result('Obsolete card')); await flushAsync(); });
    expect(container.textContent).toContain('Current card');
    expect(container.textContent).not.toContain('Obsolete card');
  });

  it('cancels the underlying board read on hide, switch and unmount', async () => {
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    getRemoteIssueBoard.mockResolvedValueOnce(baseVm({ workspaces: [ws004, ws005], boardsByWorkspace: { [ws004.id]: boardOf([]) } })).mockReturnValue(new Promise(() => {}));
    const { container } = await renderPage();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    const readSignal = () => getRemoteIssueBoard.mock.calls.at(-1)![1] as AbortSignal | undefined;
    const beforeHide = readSignal();
    visibility.mockReturnValue('hidden');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(beforeHide?.aborted).toBe(true);
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    const beforeSwitch = readSignal();
    expect(beforeSwitch?.aborted).toBe(false);
    await act(async () => { container.querySelector<HTMLButtonElement>(`[data-testid="ws-pick-${ws005.id}"]`)!.click(); });
    expect(beforeSwitch?.aborted).toBe(true);
    const beforeExit = readSignal();
    await act(async () => roots.pop()!.unmount());
    expect(beforeExit?.aborted).toBe(true);
  });

  it('evicts an inaccessible workspace instead of retaining its previous issue titles', async () => {
    const identity = { workspaces: [ws004], lastActiveWorkspaceId: ws004.id };
    getRemoteIssueBoard.mockResolvedValueOnce(baseVm({ ...identity, boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title: 'Confidential issue' })]) } }))
      .mockResolvedValue({ ...baseVm(identity), inaccessibleWorkspaceId: ws004.id });
    const { container } = await renderPage();
    expect(container.textContent).toContain('Confidential issue');
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="common.refresh"]')!.click(); await flushAsync(); });
    expect(container.textContent).not.toContain('Confidential issue');
  });

  it('keeps an issue when pending fails and never creates cards or direct rows for orphan issue tasks', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title: 'Server issue' })]) } }));
    mockTasks([task({ id: 'orphan', issueRef: 'absent-issue', title: 'Never create me' })]);
    const { container } = await renderPage();
    expect(container.textContent).toContain('Server issue');
    expect(container.textContent).not.toContain('Never create me');
    mocks.getRemoteExecutionSummary.mockRejectedValueOnce(new Error('pending failed'));
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(container.textContent).toContain('Server issue');
    expect(container.textContent).toContain('remote.taskManagement.executionUnavailable');
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')!.click(); });
    expect(rerunRemoteIssue).not.toHaveBeenCalled();
  });

  it('shows a direct task before the first issue read settles and still prepares it after a board error', async () => {
    getMulticaSettings.mockResolvedValue(baseSettings({ workspaces: [ws004] }));
    let fail!: (err: Error) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise((_resolve, reject) => { fail = reject; }));
    mockTasks([task({ title: 'Direct independent task' })]);
    getRemoteTaskRequirement.mockResolvedValue(task({ requirement: 'Ready to prepare' }));
    const { container, onPrepareRemoteTask } = await renderPage();
    expect(container.textContent).toContain('Direct independent task');
    await act(async () => { fail(new Error('temporary board error')); });
    expect(container.textContent).toContain('remote.taskManagement.syncUnavailable');
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')!.click(); });
    expect(onPrepareRemoteTask).toHaveBeenCalledTimes(1);
  });

  it('does not publish previously requested details once the workspace board returns 404', async () => {
    getRemoteIssueBoard.mockResolvedValueOnce(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } }))
      .mockResolvedValueOnce(baseVm({ workspaces: [ws004], inaccessibleWorkspaceId: ws004.id }));
    mockTasks([task()]);
    let complete!: (task: RemoteTaskVm) => void;
    getRemoteTaskRequirement.mockReturnValueOnce(new Promise(resolve => { complete = resolve; }));
    const { container, onPrepareRemoteTask } = await renderPage();
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')!.click(); });
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } }));
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    await act(async () => { complete(task()); });
    expect(onPrepareRemoteTask).not.toHaveBeenCalled();
    expect(draftMocks.prefill).not.toHaveBeenCalled();
    expect(container.querySelector('[data-hidden-busy-key]')?.getAttribute('data-hidden-busy-key')).toBe('');
  });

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
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null], [ws005.id]]);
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
    mockTasks([task({ id: 'rt-1', title: 'Some task', issueRef: 'i-1' })]);
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-1' })]),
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
    expect(getRemoteTaskRequirement).toHaveBeenCalledWith('rt-1', 'ws-004', 0, 'i-1');
    expect(draftMocks.prefill).toHaveBeenCalledWith('远程任务需求正文', {
      source: 'multica',
      remoteTaskId: 'rt-1', bindingGeneration: 0, expectedIssueId: 'i-1',
      workspaceId: 'ws-004',
      title: 'Some task',
      attachments: [{ id: 'att-1', filename: '多值测试样本.zip', contentType: 'application/zip' }],
    });
    expect(onPrepareRemoteTask).toHaveBeenCalledWith();
    expect(onSelectRun).not.toHaveBeenCalled();
  });

  it('allows read-only demo task preview and navigation without a remote write', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([issueCard()]) } }));
    mockTasks([task({ issueRef: 'issue-1' })]);
    getRemoteTaskRequirement.mockResolvedValue(task({ requirement: 'Read-only preview' }));
    const { container, onPrepareRemoteTask } = await renderPage(vi.fn(), vi.fn(), true);
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')!.click();
      container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')!.click();
    });
    expect(draftMocks.prefill).toHaveBeenCalledWith('Read-only preview', expect.objectContaining({ bindingGeneration: 0 }));
    expect(onPrepareRemoteTask).toHaveBeenCalledTimes(1);
    expect(rerunRemoteIssue).not.toHaveBeenCalled();
  });

  it('falls back to the task title when the requirement response has no body', async () => {
    mockTasks([task({ id: 'rt-1', title: 'Issue title', issueRef: 'i-1' })]);
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-1' })]),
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

  it('never exposes a review issue or its queued task, even on a matching search', async () => {
    stableMocks.realBoard = true;
    const review = issueCard({ issueId: 'review', title: 'Review match', status: 'in_review', statusCategory: 'in_review' });
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([review]) } }));
    mockTasks([task({ issueRef: 'review', title: 'Review match task' })]);
    const { container } = await renderPage();
    const assertHidden = () => {
      expect(container.querySelectorAll('section > header h2')).toHaveLength(5);
      expect(container.querySelector('[data-slot="card"]')).toBeNull();
      expect(container.textContent).not.toContain('remote.taskManagement.directTasks');
    };
    assertHidden();
    const input = container.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Review match');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    assertHidden();
  });

  it.each(['new', 'not-local', 'unconfirmed', 'revoked'] as const)('fences replaced IDs after 202 across independent reads and concurrent actions (%s)', async outcome => {
    stableMocks.realBoard = true;
    const board = (category: string) => baseVm({ workspaces: [ws004], boardsByWorkspace: {
      [ws004.id]: boardOf([issueCard({ statusCategory: category, status: category, title: 'Replace me' }), issueCard({ issueId: 'other', title: 'Other issue' })]),
    } });
    const old = task({ issueRef: 'issue-1', id: 'T1' });
    const summary = (tasks: RemoteTaskVm[]) => ({ workspaceId: ws004.id, bindingGeneration: 0, tasks, syncComplete: true });
    getRemoteIssueBoard.mockResolvedValueOnce(board('done')).mockResolvedValue(board('todo'));
    let finish!: (value: ReturnType<typeof summary>) => void;
    mocks.getRemoteExecutionSummary.mockResolvedValueOnce(summary([old])).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    if (outcome === 'unconfirmed') rerunRemoteIssue.mockRejectedValueOnce({ code: 'remote.rerun-unconfirmed' });
    else rerunRemoteIssue.mockResolvedValueOnce(undefined);
    rerunRemoteIssue.mockReturnValueOnce(new Promise(() => {}));
    const { container, onPrepareRemoteTask } = await renderPage();
    const card = (title: string) => [...container.querySelectorAll('[data-slot="card"]')].find(node => node.textContent?.includes(title))!;
    const action = (title: string, name: string) => card(title).querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.' + name + '"]');
    // The issue/action matrix is independently red in the board suite. Drive the real page from the rerun entry.
    expect(action('Replace me', 'rerunTask')).toBeTruthy();
    await act(async () => action('Replace me', 'rerunTask')!.click());
    expect(card('Replace me').closest('section')?.querySelector('h2')?.textContent).toBe('remote.taskManagement.issueStatus.todo');
    await act(async () => action('Other issue', 'rerunTask')!.click());
    const expectNoPrepare = () => expect(action('Replace me', 'executeTask')?.disabled ?? true).toBe(true);
    expectNoPrepare();
    await act(async () => finish(summary([old])));
    expectNoPrepare();
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(2);
    expect(getRemoteTaskRequirement).not.toHaveBeenCalled();
    expect(onPrepareRemoteTask).not.toHaveBeenCalled();
    if (outcome === 'revoked') {
      getRemoteIssueBoard.mockResolvedValueOnce(baseVm({ workspaces: [ws004], inaccessibleWorkspaceId: ws004.id }));
      mockTasks([old]);
      await act(async () => subscribeRemoteTaskUpdates.mock.calls[0][0]());
      getRemoteIssueBoard.mockResolvedValue(board('done'));
      await act(async () => subscribeRemoteTaskUpdates.mock.calls[0][0]());
      expect(action('Replace me', 'rerunTask')?.disabled).toBe(false);
      return;
    }
    mockTasks(outcome !== 'not-local' ? [{ ...old, id: 'T2' }] : []);
    await act(async () => subscribeRemoteTaskUpdates.mock.calls[0][0]());
    if (outcome === 'not-local') {
      expect(action('Replace me', 'executeTask')).toBeNull();
      expect(action('Replace me', 'rerunTask')?.disabled).toBe(false);
      expect(getRemoteTaskRequirement).not.toHaveBeenCalled();
      return;
    }
    expect(action('Replace me', 'executeTask')?.disabled).toBe(false);
    getRemoteTaskRequirement.mockResolvedValue(task({ requirement: 'New task only' }));
    await act(async () => action('Replace me', 'executeTask')!.click());
    expect(getRemoteTaskRequirement).toHaveBeenCalledExactlyOnceWith('T2', ws004.id, 0, 'issue-1');
    expect(onPrepareRemoteTask).toHaveBeenCalledTimes(1);
  });

  it('allows only a manual retry of unconfirmed done + T1 after both reads, without releasing T1 for prepare', async () => {
    stableMocks.realBoard = true;
    const board = (category: string) => baseVm({ workspaces: [ws004], boardsByWorkspace: {
      [ws004.id]: boardOf([issueCard({ status: category, statusCategory: category })]),
    } });
    let publishDone!: (value: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockResolvedValueOnce(board('done')).mockReturnValueOnce(new Promise(resolve => { publishDone = resolve; })).mockResolvedValue(board('todo'));
    mockTasks([task({ id: 'T1', issueRef: 'issue-1' })]);
    rerunRemoteIssue.mockRejectedValueOnce({ code: 'remote.rerun-unconfirmed' }).mockRejectedValueOnce({ code: 'remote.claim-conflict' });
    const { container, onPrepareRemoteTask } = await renderPage();
    const action = (name: string) => container.querySelector<HTMLButtonElement>(`button[aria-label="conversation.sidebar.remoteTasks.${name}"]`);
    await act(async () => action('rerunTask')!.click());
    expect(action('rerunTask')?.disabled).toBe(true);
    await act(async () => publishDone(board('done')));
    expect(action('rerunTask')?.disabled).toBe(false);
    expect(action('executeTask')).toBeNull();
    expect(rerunRemoteIssue).toHaveBeenCalledTimes(1);
    await act(async () => action('rerunTask')!.click());
    expect(rerunRemoteIssue).toHaveBeenCalledTimes(2);
    expect(action('executeTask')?.disabled).toBe(true);
    await act(async () => action('executeTask')!.click());
    expect(getRemoteTaskRequirement).not.toHaveBeenCalled();
    expect(onPrepareRemoteTask).not.toHaveBeenCalled();
  });

  it('waits for the post-202 board read when a hidden submission settles and T2 arrives first on wake', async () => {
    stableMocks.realBoard = true;
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    const board = (category: string) => baseVm({ workspaces: [ws004], boardsByWorkspace: {
      [ws004.id]: boardOf([issueCard({ status: category, statusCategory: category })]),
    } });
    let finishBoard!: (vm: RemoteIssueBoardVm) => void;
    let accept!: () => void;
    getRemoteIssueBoard.mockResolvedValueOnce(board('done')).mockReturnValueOnce(new Promise(resolve => { finishBoard = resolve; }));
    mockTasks([task({ id: 'T1', issueRef: 'issue-1' })]);
    rerunRemoteIssue.mockReturnValueOnce(new Promise(resolve => { accept = () => resolve(undefined); }));
    const { container } = await renderPage();
    const action = (name: string) => container.querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.' + name + '"]');
    await act(async () => action('rerunTask')!.click());
    visibility.mockReturnValue('hidden');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); accept(); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(1);
    mockTasks([task({ id: 'T2', issueRef: 'issue-1' })]);
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(2);
    expect(action('rerunTask')?.disabled).toBe(true);
    expect(action('executeTask')).toBeNull();
    await act(async () => finishBoard(board('todo')));
    expect(action('executeTask')?.disabled).toBe(false);
    expect(action('rerunTask')).toBeNull();
    expect(getRemoteTaskRequirement).not.toHaveBeenCalled();
    expect(rerunRemoteIssue).toHaveBeenCalledTimes(1);
  });

  it('does not prefill or retry when a remounted page reads a task fenced by the command', async () => {
    stableMocks.realBoard = true;
    const board = (category: string) => baseVm({ workspaces: [ws004], boardsByWorkspace: {
      [ws004.id]: boardOf([issueCard({ status: category, statusCategory: category })]),
    } });
    getRemoteIssueBoard.mockResolvedValueOnce(board('done')).mockResolvedValue(board('todo'));
    mockTasks([task({ id: 'T1', issueRef: 'issue-1' })]);
    rerunRemoteIssue.mockRejectedValue({ code: 'remote.rerun-unconfirmed' });
    const first = await renderPage();
    await act(async () => first.container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')!.click());
    await act(async () => roots.pop()!.unmount());
    // The new mount has no view reservation. Rust still refuses the old task ID.
    getRemoteTaskRequirement.mockRejectedValue({ code: 'remote.claim-conflict' });
    const second = await renderPage();
    await act(async () => second.container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')!.click());
    expect(getRemoteTaskRequirement).toHaveBeenCalledExactlyOnceWith('T1', ws004.id, 0, 'issue-1');
    expect(draftMocks.prefill).not.toHaveBeenCalled();
    expect(second.onPrepareRemoteTask).not.toHaveBeenCalled();
    expect(rerunRemoteIssue).toHaveBeenCalledTimes(1);
    expect(second.container.textContent).toContain('mock-error');
  });

  it('reruns a blocked issue without task history and refreshes both reads after 202', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-done', statusCategory: 'blocked' })]),
      },
    }));
    rerunRemoteIssue.mockResolvedValue(undefined);
    const { container } = await renderPage();
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);

    const rerunBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]') as HTMLButtonElement;
    expect(rerunBtn).toBeTruthy();
    await act(async () => { rerunBtn.click(); rerunBtn.click(); });
    await act(async () => { await flushAsync(); });

    expect(rerunRemoteIssue.mock.calls).toEqual([['ws-004', 'i-done', 0, expect.any(String)]]);
    expect(container.querySelector('[role="status"]')?.textContent).toBe('remote.taskManagement.rerunAccepted');
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(2);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
  });

  it.each(['rerunAccepted', 'rerunUnconfirmed'] as const)('does not carry %s across workspace changes or restored access', async (outcome) => {
    const identity = { workspaces: [ws004, ws005], lastActiveWorkspaceId: ws004.id };
    const board = (id: string) => baseVm({ ...identity, boardsByWorkspace: { [id]: boardOf([issueCard({ issueId: 'blocked', statusCategory: 'blocked' })]) } });
    getRemoteIssueBoard.mockImplementation(async id => board(id ?? ws004.id));
    if (outcome === 'rerunAccepted') rerunRemoteIssue.mockResolvedValue(undefined);
    else rerunRemoteIssue.mockRejectedValue({ code: 'remote.rerun-unconfirmed', params: {} });
    const { container } = await renderPage();
    const rerun = () => act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')!.click(); });
    const notice = () => container.querySelector('[role="status"]')?.textContent;
    const pick = (id: string) => act(async () => { container.querySelector<HTMLButtonElement>(`[data-testid="ws-pick-${id}"]`)!.click(); });
    await rerun();
    expect(notice()).toBe(`remote.taskManagement.${outcome}`);
    await pick(ws005.id);
    expect(notice()).toBeUndefined();
    await pick(ws004.id);
    expect(notice()).toBeUndefined();
    await rerun();
    expect(notice()).toBe(`remote.taskManagement.${outcome}`);
    getRemoteIssueBoard.mockResolvedValueOnce(baseVm({ ...identity, inaccessibleWorkspaceId: ws004.id }));
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(notice()).toBeUndefined();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(notice()).toBeUndefined();
  });

  it('does not replace a newer rerun notice when an earlier submission settles last', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: {
      [ws004.id]: boardOf(['older', 'newer'].map(issueId => issueCard({ issueId, statusCategory: 'blocked' }))),
    } }));
    let finishOlder!: () => void;
    rerunRemoteIssue.mockReturnValueOnce(new Promise<void>(resolve => { finishOlder = resolve; }))
      .mockRejectedValueOnce({ code: 'remote.rerun-unconfirmed', params: {} });
    const { container } = await renderPage();
    const rerun = (id: string) => act(async () => { container.querySelector<HTMLButtonElement>(`[data-testid="issue-${id}"] button`)!.click(); });
    await rerun('older');
    await rerun('newer');
    await act(async () => finishOlder());
    expect(container.querySelector('[role="status"]')?.textContent).toBe('remote.taskManagement.rerunUnconfirmed');
    expect(rerunRemoteIssue).toHaveBeenCalledTimes(2);
  });

  it('reports an unconfirmed rerun and refreshes both reads without resending', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: {
      [ws004.id]: boardOf([issueCard({ issueId: 'i-done', statusCategory: 'blocked' })]),
    } }));
    rerunRemoteIssue.mockRejectedValue({ code: 'remote.rerun-unconfirmed', params: {} });
    const { container } = await renderPage();
    const button = container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')!;
    await act(async () => { button.click(); button.click(); await flushAsync(); });
    expect(container.querySelector('[role="status"]')?.textContent).toBe('remote.taskManagement.rerunUnconfirmed');
    expect(container.textContent).not.toContain('mock-error');
    expect(rerunRemoteIssue.mock.calls).toEqual([['ws-004', 'i-done', 0, expect.any(String)]]);
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(2);
  });

  it('shows the structured rejection and keeps the board when rerun is refused', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({
      workspaces: [ws004],
      lastActiveWorkspaceId: 'ws-004',
      boardsByWorkspace: {
        'ws-004': boardOf([issueCard({ issueId: 'i-done', statusCategory: 'blocked' })]),
      },
    }));
    rerunRemoteIssue.mockRejectedValue({ code: 'remote.rerun-rejected', params: {} });
    const { container } = await renderPage();

    const rerunBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]') as HTMLButtonElement;
    await act(async () => { rerunBtn.click(); });
    await act(async () => { await flushAsync(); });

    expect(rerunRemoteIssue).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[role="status"]')).toBeNull();
    expect(container.textContent).toContain('mock-error');
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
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
    expect(mocks.getRemoteExecutionHistory).toHaveBeenCalledTimes(1);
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
    expect(getRemoteIssueBoard).toHaveBeenLastCalledWith(ws004.id, expect.any(AbortSignal));
    await act(async () => { container.querySelector<HTMLButtonElement>('[data-testid="ws-pick-ws-005"]')!.click(); });
    expect(getRemoteIssueBoard).toHaveBeenLastCalledWith(ws005.id, expect.any(AbortSignal));
    expect(container.textContent).not.toContain('Card A');
    expect(container.textContent).not.toContain('remote.taskManagement.syncUnavailable');
    await act(async () => { finishNew(second); finishOld(first); });
    expect(container.textContent).toContain('Card B');
    await advance(10_000);
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null], [ws004.id], [ws005.id], [ws005.id]]);
    expect(getMulticaSettings).toHaveBeenCalledTimes(1);
  });

  it.each(['workspace', 'credential'] as const)('applies late %s denial to a cached board after hiding, before any new board arrives', async kind => {
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    const identity = { workspaces: [ws004], lastActiveWorkspaceId: ws004.id };
    const board = baseVm({ ...identity, boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title: 'Private card' })]) } });
    mockTasks([task({ title: 'Private direct task' })]);
    let finish!: (vm: RemoteIssueBoardVm) => void;
    let onWake!: (vm: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockResolvedValueOnce(board).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }))
      .mockReturnValueOnce(new Promise(resolve => { onWake = resolve; }));
    const { container } = await renderPage();
    expect(container.textContent).toContain('Private card');
    expect(container.querySelector('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')).not.toBeNull();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    visibility.mockReturnValue('hidden');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(getRemoteIssueBoard.mock.calls[1][1]?.aborted).toBe(true);
    await act(async () => { finish(baseVm({ ...identity, ...(kind === 'workspace' ? { inaccessibleWorkspaceId: ws004.id } : { authInvalidated: true }) })); });
    const message = kind === 'workspace' ? 'remote.taskManagement.workspaceInaccessible' : 'remote.taskManagement.authInvalidated.title';
    expect(container.textContent).toContain(message);
    expect(container.textContent).not.toContain('Private');
    expect(container.querySelector('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')).toBeNull();
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(container.textContent).toContain(message);
    if (kind === 'credential') {
      await act(async () => { onWake(board); }); // Same credentials cannot clear a PAT invalidation.
      expect(container.textContent).toContain(message);
      expect(container.textContent).not.toContain('Private');
    }
  });

  it.each(['visible', 'switched-away'] as const)('ignores an earlier workspace denial after a newer %s authorization of the same workspace', async target => {
    const identity = { workspaces: [ws004, ws005], lastActiveWorkspaceId: ws004.id };
    const a = baseVm({ ...identity, boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title: 'Authorized A' })]) } });
    const b = baseVm({ ...identity, boardsByWorkspace: { [ws005.id]: boardOf([]) } });
    let finish!: (vm: RemoteIssueBoardVm) => void;
    let grant!: (vm: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockResolvedValueOnce(a).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }))
      .mockResolvedValueOnce(b).mockReturnValueOnce(new Promise(resolve => { grant = resolve; })).mockResolvedValueOnce(b).mockReturnValueOnce(new Promise(() => {}));
    const { container } = await renderPage();
    const pick = (id: string) => act(async () => { container.querySelector<HTMLButtonElement>(`[data-testid="ws-pick-${id}"]`)!.click(); });
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    await pick(ws005.id); await pick(ws004.id);
    if (target === 'visible') {
      await act(async () => { grant(a); });
      expect(container.textContent).toContain('Authorized A');
    }
    await pick(ws005.id);
    if (target === 'switched-away') {
      await act(async () => { grant(a); });
      expect(container.textContent).not.toContain('Authorized A'); // An authorization is not a card publication.
    }
    await act(async () => { finish(baseVm({ ...identity, inaccessibleWorkspaceId: ws004.id })); });
    await pick(ws004.id);
    expect(container.textContent).not.toContain('remote.taskManagement.workspaceInaccessible');
  });

  it('quarantines a late 404 for A while viewing B and never exposes A on return before fresh authorization', async () => {
    const identity = { workspaces: [ws004, ws005], lastActiveWorkspaceId: ws004.id };
    const first = baseVm({ ...identity, boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title: 'Secret A' })]) } });
    const second = baseVm({ ...identity, boardsByWorkspace: { [ws005.id]: boardOf([issueCard({ title: 'Allowed B' })]) } });
    let denyA!: (board: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockResolvedValueOnce(first).mockReturnValueOnce(new Promise(resolve => { denyA = resolve; }))
      .mockResolvedValueOnce(second).mockReturnValueOnce(new Promise(() => {}));
    const { container } = await renderPage();
    const pick = (id: string) => act(async () => { container.querySelector<HTMLButtonElement>(`[data-testid="ws-pick-${id}"]`)!.click(); });
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    await pick(ws005.id);
    await act(async () => { denyA(baseVm({ ...identity, inaccessibleWorkspaceId: ws004.id })); });
    expect(container.textContent).toContain('Allowed B');
    await pick(ws004.id);
    expect(container.textContent).not.toContain('Secret A');
    expect(container.textContent).toContain('remote.taskManagement.workspaceInaccessible');
  });

  it('retains the first A denial across the first B success when settings arrive before both boards', async () => {
    const identity = { workspaces: [ws004, ws005], lastActiveWorkspaceId: ws004.id };
    getMulticaSettings.mockResolvedValue(baseSettings({ workspaces: identity.workspaces, activeWorkspaceId: ws004.id }));
    let denyA!: (board: RemoteIssueBoardVm) => void;
    let allowB!: (board: RemoteIssueBoardVm) => void;
    let allowA!: (board: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise(resolve => { denyA = resolve; }))
      .mockReturnValueOnce(new Promise(resolve => { allowB = resolve; }))
      .mockReturnValueOnce(new Promise(resolve => { allowA = resolve; }));
    const { container } = await renderPage();
    const pick = (id: string) => act(async () => { container.querySelector<HTMLButtonElement>(`[data-testid="ws-pick-${id}"]`)!.click(); });
    await pick(ws005.id);
    await act(async () => denyA(baseVm({ ...identity, inaccessibleWorkspaceId: ws004.id })));
    await act(async () => allowB(baseVm({ ...identity, boardsByWorkspace: { [ws005.id]: boardOf([]) } })));
    const reads = mocks.getRemoteExecutionSummary.mock.calls.length;
    await pick(ws004.id);
    expect(container.textContent).toContain('remote.taskManagement.workspaceInaccessible');
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(reads);
    await act(async () => allowA(baseVm({ ...identity, boardsByWorkspace: { [ws004.id]: boardOf([]) } })));
    expect(container.textContent).not.toContain('remote.taskManagement.workspaceInaccessible');
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(reads + 1);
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
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null], [ws005.id]]);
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
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null], [ws004.id]]);
    expect(container.querySelector('[data-testid="board"]')).not.toBeNull();
  });

  it('evicts a removed membership and its actions while its same-binding board read is still pending', async () => {
    let finishA!: (vm: RemoteIssueBoardVm) => void;
    let finishB!: (vm: RemoteIssueBoardVm) => void;
    mockTasks([task({ title: 'Removed A' })]);
    const a = baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } });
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
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null], [ws004.id], [ws005.id]]);
    await act(async () => { finishB(b); finishA(a); });
    expect(container.textContent).toContain('Authorized B');
    expect(container.textContent).not.toContain('Removed A');
  });

  it('retires old titles and task locators when execution observes a newer binding before board or settings', async () => {
    getMulticaSettings.mockResolvedValueOnce(baseSettings({ workspaces: [ws004], bindingGeneration: 1 })).mockReturnValue(new Promise(() => {}));
    getRemoteIssueBoard.mockResolvedValueOnce(baseVm({ workspaces: [ws004], bindingGeneration: 1, boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title: 'Private old issue' })]) } })).mockReturnValue(new Promise(() => {}));
    const summary = { workspaceId: ws004.id, bindingGeneration: 1, tasks: [task({ title: 'Private old direct' })], syncComplete: true };
    mocks.getRemoteExecutionSummary.mockResolvedValueOnce(summary).mockResolvedValueOnce({ ...summary, bindingGeneration: 2, tasks: [] });
    const { container } = await renderPage();
    expect(container.textContent).toContain('Private old direct');
    await act(async () => { subscribeRemoteSourceSettingsUpdates.mock.calls[0][0](); });
    expect(container.textContent).not.toContain('Private old issue');
    expect(container.textContent).not.toContain('Private old direct');
  });

  it('overlays only the latest partial on the complete baseline and drops both on loss of access', async () => {
    const board = baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } });
    getRemoteIssueBoard.mockResolvedValue(board);
    const summary = (syncComplete: boolean, ...rows: [string, string][]) => ({
      workspaceId: ws004.id, bindingGeneration: 0, syncComplete,
      tasks: rows.map(([id, title]) => task({ id, title })),
    });
    mocks.getRemoteExecutionSummary
      .mockResolvedValueOnce(summary(true, ['stable', 'Original title'], ['stable-2', 'Baseline only']))
      .mockResolvedValueOnce(summary(false, ['stable', 'Updated title'], ['p1', 'First partial']))
      .mockResolvedValueOnce(summary(false, ['p2', 'Second partial']))
      .mockResolvedValue(summary(false, ['p3', 'Third partial']));
    const { container } = await renderPage();
    const refresh = () => act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    await refresh();
    expect(container.textContent).toContain('Updated title');
    expect(container.textContent).not.toContain('Original title');
    expect(container.textContent).toContain('First partial');
    await refresh();
    expect(container.textContent).toContain('Original title');
    expect(container.textContent).toContain('Baseline only');
    expect(container.textContent).toContain('Second partial');
    expect(container.textContent).not.toContain('Updated title');
    expect(container.textContent).not.toContain('First partial');
    await refresh();
    expect(container.textContent).toContain('Third partial');
    expect(container.textContent).not.toContain('Second partial');
    getRemoteIssueBoard.mockResolvedValueOnce({ ...board, inaccessibleWorkspaceId: ws004.id, boardsByWorkspace: {} });
    await refresh();
    expect(container.textContent).not.toContain('Original title');
    expect(container.textContent).not.toContain('Third partial');
    // A partial after access is restored starts with no pre-revocation baseline.
    await refresh();
    expect(container.textContent).toContain('Third partial');
    expect(container.textContent).not.toContain('Baseline only');
  });

  it('retains direct task session locators but disables execution on a partial summary', async () => {
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } }));
    const summary = { workspaceId: ws004.id, bindingGeneration: 0, tasks: [task({ title: 'Queued direct' })], syncComplete: true };
    mocks.getRemoteExecutionHistory.mockResolvedValue({ ...summary, tasks: [task({ id: 'done', status: 'completed', title: 'Saved session', runId: 'r', projectId: 'p', localTaskId: 't' })] });
    mocks.getRemoteExecutionSummary.mockResolvedValueOnce(summary).mockResolvedValueOnce({ ...summary, tasks: [], syncComplete: false });
    const { container } = await renderPage();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(container.textContent).toContain('Saved session');
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.executeTask"]')?.click(); });
    expect(getRemoteTaskRequirement).not.toHaveBeenCalled();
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
    mockTasks([task()]);
    getRemoteIssueBoard.mockResolvedValueOnce(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } }))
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

  it.each([false, true])('restarts one cancelled visible read regardless of hidden invalidation=%s', async (changed) => {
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
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(3);
    await act(async () => { finish(populated); });
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null], [ws004.id], [ws004.id]]);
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
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null]]);
    visibility.mockReturnValue('hidden');
    await advance(20_000);
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(1);
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    await focus();
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null], [ws004.id]]);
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
    expect(getRemoteIssueBoard.mock.calls.map(([id]) => [id])).toEqual([[null], [ws004.id]]);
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
  it('filters cards by search (issue title / issue key), composes with the kind filter and restores on clear', async () => {
    mockTasks([task({ issueRef: 'i-2', title: 'PAYMENT regression test' })]);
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

    // 只命中本机 task 的关键字不会改变镜像结果。
    await type('payment');
    expect(container.querySelector('[data-testid="issue-i-1"]')).toBeNull();
    expect(container.querySelector('[data-testid="issue-i-2"]')).toBeNull();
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
    await type('regression');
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
  it('never restores a removed direct task from a read that began before removal, but a new read restores a view-hidden queued task', async () => {
    const tasks = [task({ id: 'old', status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r' }), task({ id: 'queued' })];
    const summary = { workspaceId: ws004.id, bindingGeneration: 0, tasks, syncComplete: true };
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } }));
    let finish!: (value: typeof summary) => void;
    const live = { ...summary, tasks: tasks.slice(1) }, history = { ...summary, tasks: tasks.slice(0, 1) };
    mocks.getRemoteExecutionSummary.mockResolvedValueOnce(live).mockReturnValueOnce(new Promise(resolve => { finish = resolve; })).mockResolvedValue(live);
    let finishHistory!: (value: typeof history) => void;
    mocks.getRemoteExecutionHistory.mockResolvedValueOnce(history).mockReturnValueOnce(new Promise(resolve => { finishHistory = resolve; })).mockResolvedValue({ ...history, tasks: [] });
    const { container } = await renderPage();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    const remove = (id: string) => act(async () => { container.querySelector<HTMLButtonElement>(`[data-testid="task-${id}"] [aria-label="conversation.sidebar.remoteTasks.removeTask"]`)!.click(); });
    await remove('old'); await remove('queued');
    await act(async () => { finish(live); finishHistory(history); });
    expect(container.querySelector('[data-testid="task-old"]')).toBeNull();
    expect(container.querySelector('[data-testid="task-queued"]')).toBeNull();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(container.querySelector('[data-testid="task-old"]')).toBeNull();
    expect(container.querySelector('[data-testid="task-queued"]')).not.toBeNull();
  });

  it('keeps a direct task deleted before the first board arrives through same-binding board and partial reads', async () => {
    getMulticaSettings.mockResolvedValue(baseSettings({ workspaces: [ws004] }));
    const board = baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([issueCard({ title: 'First board' })]) } });
    let finishBoard!: (value: RemoteIssueBoardVm) => void;
    getRemoteIssueBoard.mockReturnValueOnce(new Promise(resolve => { finishBoard = resolve; })).mockResolvedValue(board);
    const summary = { workspaceId: ws004.id, bindingGeneration: 0, syncComplete: true, tasks: [task({ id: 'terminal', status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r' })] };
    mocks.getRemoteExecutionHistory.mockResolvedValueOnce(summary).mockResolvedValue({ ...summary, syncComplete: false });
    const { container } = await renderPage();
    const row = () => container.querySelector('[data-testid="task-terminal"]');
    expect(container.textContent).not.toContain('First board');
    await act(async () => { row()!.querySelector<HTMLButtonElement>('[aria-label="conversation.sidebar.remoteTasks.removeTask"]')!.click(); });
    expect(mocks.removeRemoteCompletedTask.mock.calls).toEqual([['terminal', ws004.id, 0, { projectId: 'p', taskId: 't', runId: 'r' }, expect.any(String)]]);
    expect(row()).toBeNull();
    await act(async () => finishBoard(board));
    expect(container.textContent).toContain('First board');
    expect(row()).toBeNull();
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(2);
    expect(row()).toBeNull();
  });

  it('reconciles a direct history deletion once per relevant mount without board or live reads', async () => {
    const old = task({ id: 'same', status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r' });
    const history = { workspaceId: ws004.id, bindingGeneration: 0, syncComplete: true, tasks: [old] };
    mocks.getRemoteExecutionHistory.mockResolvedValue(history);
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } }));
    await renderPage();
    const { container } = await renderPage();
    mocks.removeRemoteCompletedTask.mockImplementation(async (_id, ws, _generation, _locator, origin) => {
      mocks.getRemoteExecutionHistory.mockResolvedValue({ ...history, tasks: [] });
      for (const [notify] of subscribeRemoteTaskUpdates.mock.calls) notify(origin, ws);
      await flushAsync();
      return true;
    });
    await act(async () => { container.querySelector<HTMLButtonElement>('[data-testid="task-same"] [aria-label="conversation.sidebar.remoteTasks.removeTask"]')!.click(); await flushAsync(); });
    expect(getRemoteIssueBoard).toHaveBeenCalledTimes(2);
    expect(mocks.getRemoteExecutionSummary).toHaveBeenCalledTimes(2);
    expect(mocks.getRemoteExecutionHistory).toHaveBeenCalledTimes(4);
    expect(mocks.removeRemoteCompletedTask.mock.calls[0]).toEqual(['same', ws004.id, 0, { projectId: 'p', taskId: 't', runId: 'r' }, expect.any(String)]);
  });

  it('never hides a same-ID replacement when a delete reply races a newer history row', async () => {
    const old = task({ id: 'same', status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r', title: 'Old run' });
    const history = { workspaceId: ws004.id, bindingGeneration: 0, syncComplete: true, tasks: [old] };
    mocks.getRemoteExecutionHistory.mockResolvedValueOnce(history).mockResolvedValueOnce({ ...history, tasks: [{ ...old, runId: 'r2', title: 'New run' }] }).mockRejectedValue(new Error('history unavailable'));
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } }));
    const { container } = await renderPage();
    let finish!: (removed: boolean) => void;
    mocks.removeRemoteCompletedTask.mockReturnValue(new Promise(resolve => { finish = resolve; }));
    await act(async () => { container.querySelector<HTMLButtonElement>('[data-testid="task-same"] [aria-label="conversation.sidebar.remoteTasks.removeTask"]')!.click(); });
    await act(async () => { subscribeRemoteTaskUpdates.mock.calls[0][0](); });
    expect(container.textContent).toContain('New run');
    await act(async () => { finish(true); await flushAsync(); });
    expect(container.textContent).toContain('New run');
  });

  it('removes a terminal direct task by deleting its local history entry', async () => {
    mockTasks([task({ id: 'rt-d-q', title: 'DirectQueued' })]);
    mocks.getRemoteExecutionHistory.mockResolvedValueOnce({ workspaceId: ws004.id, bindingGeneration: 0, syncComplete: true, tasks: [task({ id: 'rt-d-done', status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r', title: 'DirectDone' })] });
    getRemoteIssueBoard.mockResolvedValue(baseVm({ workspaces: [ws004], boardsByWorkspace: { [ws004.id]: boardOf([]) } }));
    const { container } = await renderPage();

    await act(async () => {
      (container.querySelector('[data-testid="task-rt-d-done"] button[aria-label="conversation.sidebar.remoteTasks.removeTask"]') as HTMLButtonElement).click();
    });
    await act(async () => { await flushAsync(); });

    expect(mocks.removeRemoteCompletedTask.mock.calls).toEqual([['rt-d-done', 'ws-004', 0, { projectId: 'p', taskId: 't', runId: 'r' }, expect.any(String)]]);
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

  it('retains only the selected workspace even when other previously viewed spaces are still bound', () => {
    const boardC = boardOf([issueCard({ issueId: 'i-c' })]);
    const previous = baseVm({ workspaces: [ws1, ws2], boardsByWorkspace: { 'ws-1': boardA, 'ws-2': boardC } });
    const next = baseVm({ workspaces: [ws1, ws2], boardsByWorkspace: { 'ws-1': boardB } });
    const merged = mergeBoardSnapshot(previous, next);
    expect(merged.retainedWorkspaceIds).toEqual([]);
    // 出席空间整表替换（新数据），缺席空间保留上一轮成功快照（不降级、不淘汰）。
    expect(merged.board.boardsByWorkspace['ws-1']).toBe(boardB);
    expect(merged.board.boardsByWorkspace['ws-2']).toBeUndefined();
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
    expect(filterCardsBySearch(cards, 'payment')).toEqual([]);
    expect(filterCardsBySearch(cards, 'pay-101')).toEqual([cards[0]]);
    expect(filterCardsBySearch(cards, '登录')).toEqual([cards[1]]);
    expect(filterCardsBySearch(cards, 'profile')).toEqual([cards[2]]);
  });

  it('does not discover cards from task titles', () => {
    expect(filterCardsBySearch(cards, 'regression')).toEqual([]);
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
