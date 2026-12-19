/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot } from 'react-dom/client';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

// `t` 跨渲染稳定；返回 key 本身便于断言（列头/徽章/aria-label 都走 i18n key）。
// 带 opts（如 loadMore 的 { count }）时返回 `key|count`，供插值断言。
const stableMocks = vi.hoisted(() => ({
  readOnly: false,
  t: (key: string, opts?: { count?: number }) =>
    opts?.count !== undefined ? `${key}|${opts.count}` : key,
}));
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: stableMocks.t }),
  initReactI18next: { type: '3rdParty', init: () => {} },
}));

vi.mock('lucide-react', () => ({
  Loader2: () => null,
  Play: () => null,
  RotateCcw: () => null,
  Trash2: () => null,
}));

vi.mock('@/lib/utils', () => ({
  cn: (...args: unknown[]) => args.filter(Boolean).join(' '),
}));

vi.mock('@/components/ReadOnlyExperience', () => ({
  useReadOnlyExperience: () => stableMocks.readOnly,
}));

// 溢出 tooltip hook：桩掉交互，仅保留 ref/受控 open 形状（真实溢出行为在专属套件覆盖）。
vi.mock('@/hooks/useOverflowTooltip', () => ({
  useOverflowTooltip: () => ({
    valueRef: null,
    tooltipOpen: false,
    handleTooltipOpenChange: vi.fn(),
    handleTooltipFocus: vi.fn(),
    hideTooltip: vi.fn(),
  }),
}));

vi.mock('@/components/ui/card', () => ({
  Card: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
  CardContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
}));
vi.mock('@/components/ui/badge', () => ({
  Badge: ({ children }: { children?: ReactNode }) => <span>{children}</span>,
}));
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

import { formatLocalDateTime, splitDateTimeParts } from '@/lib/datetime';
import {
  RemoteTaskBoard,
  bucketIssuesByCategory,
  visibleIssueKind,
  isTaskReady,
  pickQueuedTask,
  pickLatestTerminalTask,
  pickLocalRunTarget,
  canRerunIssueCard,
  RERUN_ELIGIBLE_ISSUE_CATEGORIES,
  ISSUE_CATEGORY_TONE,
  BOARD_COLUMNS,
  VISIBLE_BOARD_COLUMNS,
  COLUMN_PAGE_SIZE,
  REMOTE_STATUS_TONE,
  REMOTE_ISSUE_KIND_TONE,
} from '@/components/conversation/RemoteTaskBoard';
import type { RemoteIssueCard as RemoteIssueCardVm, RemoteTaskVm } from '@/types';

function task(overrides: Partial<RemoteTaskVm> = {}): RemoteTaskVm {
  return {
    id: 'rt-1',
    issueRef: null,
    status: 'queued',
    workspaceId: 'ws-1',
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

function issueCard(overrides: Partial<RemoteIssueCardVm> = {}): RemoteIssueCardVm {
  return {
    issueId: 'issue-1',
    issueKey: 'GB-1',
    title: 'Issue',
    statusCategory: 'todo',
    statusName: null,
    status: 'todo',
    position: 1,
    assigneeType: 'agent',
    assigneeName: null,
    updatedAt: '2026-12-08T00:00:00Z',
    kind: null,
    tasks: [],
    dpmsLinkPending: false,
    ...overrides,
  };
}

afterEach(() => {
  stableMocks.readOnly = false;
  document.body.innerHTML = '';
});

// 纯函数分桶：issue 看板的接口层不变量（7 类正确 + 闭集外丢弃 + 保序 + 空输入）。
describe('bucketIssuesByCategory', () => {
  it('exposes exactly the 7 issue-category columns and returns empty buckets for empty input', () => {
    expect(BOARD_COLUMNS).toEqual(['backlog', 'todo', 'in_progress', 'in_review', 'done', 'blocked', 'cancelled']);
    const buckets = bucketIssuesByCategory([]);
    for (const category of BOARD_COLUMNS) {
      expect(buckets[category]).toEqual([]);
    }
  });

  it('distributes cards into the matching category bucket', () => {
    const cards = BOARD_COLUMNS.map((category) => issueCard({ issueId: `i-${category}`, statusCategory: category }));
    const buckets = bucketIssuesByCategory(cards);
    for (const category of BOARD_COLUMNS) {
      expect(buckets[category].map((c) => c.issueId)).toEqual([`i-${category}`]);
    }
  });

  it('drops cards whose category is outside the closed set (不展示未知列的接口层兜底)', () => {
    const unknown = issueCard({ issueId: 'u', statusCategory: 'wat' });
    const todo = issueCard({ issueId: 't', statusCategory: 'todo' });
    const buckets = bucketIssuesByCategory([unknown, todo]);
    expect(buckets.todo).toEqual([todo]);
    expect(Object.values(buckets).flat()).toEqual([todo]);
  });

  it('sorts by position within each column, not by issue ID or activity date', () => {
    const a = issueCard({ issueId: 'a', statusCategory: 'done', position: 2, updatedAt: '2026-12-08' });
    const b = issueCard({ issueId: 'b', statusCategory: 'done', position: 1, updatedAt: '2026-01-01' });
    const c = issueCard({ issueId: 'c', statusCategory: 'blocked' });
    const buckets = bucketIssuesByCategory([c, a, b]);
    expect(buckets.done.map((x) => x.issueId)).toEqual(['b', 'a']);
    expect(buckets.blocked.map((x) => x.issueId)).toEqual(['c']);
  });
});

// 7 类 issue category → 看板词汇配色（待办池/已取消=灰、待办=蓝、进行中=黄、已阻塞=红、已完成=绿）。
describe('issue category tone config', () => {
  it('maps every category to its board-vocabulary color', () => {
    expect(ISSUE_CATEGORY_TONE.backlog).toMatch(/muted/);
    expect(ISSUE_CATEGORY_TONE.cancelled).toMatch(/muted/);
    expect(ISSUE_CATEGORY_TONE.todo).toMatch(/sky/);
    expect(ISSUE_CATEGORY_TONE.in_progress).toMatch(/amber/);
    expect(ISSUE_CATEGORY_TONE.blocked).toMatch(/destructive/);
    expect(ISSUE_CATEGORY_TONE.done).toMatch(/emerald/);
    expect(Object.keys(ISSUE_CATEGORY_TONE).sort()).toEqual([...BOARD_COLUMNS].sort());
  });
});

// task 执行状态徽标：4 canonical status 各有色调（task 降为卡内执行徽标）。
describe('remote status tone config', () => {
  it('maps every canonical status to its board-vocabulary color', () => {
    expect(REMOTE_STATUS_TONE.queued).toMatch(/muted/);
    expect(REMOTE_STATUS_TONE.running).toMatch(/amber/);
    expect(REMOTE_STATUS_TONE.completed).toMatch(/emerald/);
    expect(REMOTE_STATUS_TONE.failed).toMatch(/destructive/);
    expect(Object.keys(REMOTE_STATUS_TONE).sort()).toEqual(['completed', 'dispatched', 'failed', 'queued', 'running']);
  });

});

// issue 类型徽标 + 已就绪谓词（story dev/test 拆分；正向确认）。
describe('remote issue kind badge and ready predicate', () => {
  it('renders badges only for dev/test/bug and hides general/missing kinds', () => {
    expect(visibleIssueKind('dev')).toBe('dev');
    expect(visibleIssueKind('test')).toBe('test');
    expect(visibleIssueKind('bug')).toBe('bug');
    // general 与缺字段不渲染徽标（对齐 multica 自有 views 的 hideGeneral 惯例）。
    expect(visibleIssueKind('general')).toBeNull();
    expect(visibleIssueKind(null)).toBeNull();
    // 未知类型同样不渲染（前向兼容：新类型不猜文案）。
    expect(visibleIssueKind('epic')).toBeNull();
  });

  it('maps every badge kind to its own tone', () => {
    expect(REMOTE_ISSUE_KIND_TONE.dev).toMatch(/sky/);
    expect(REMOTE_ISSUE_KIND_TONE.test).toMatch(/violet/);
    expect(REMOTE_ISSUE_KIND_TONE.bug).toMatch(/destructive/);
  });

  it('flags only ready test tasks (正向谓词：test 且 readiness === true 才标「已就绪」)', () => {
    expect(isTaskReady({ kind: 'dev', readiness: true })).toBe(false);
    expect(isTaskReady({ kind: 'bug', readiness: true })).toBe(false);
    expect(isTaskReady({ kind: null, readiness: true })).toBe(false);
    expect(isTaskReady({ kind: 'test', readiness: true })).toBe(true);
    expect(isTaskReady({ kind: 'test', readiness: false })).toBe(false);
    expect(isTaskReady({ kind: 'test', readiness: null })).toBe(false);
  });
});

// 卡内 task 选取规则：主 task / 可执行 / 最新带本地链接的终态。
describe('card task pickers', () => {
  it('pickQueuedTask returns the first queued task on a todo card and gates on running siblings', () => {
    expect(pickQueuedTask({ tasks: [] })).toBeNull();
    const running = task({ id: 'r', status: 'running' });
    const queued = task({ id: 'q', status: 'queued' });
    const queued2 = task({ id: 'q2', status: 'queued' });
    const done = task({ id: 'd', status: 'completed' });
    expect(pickQueuedTask({ tasks: [queued, queued2] })).toBe(queued);
    expect(pickQueuedTask({ tasks: [{ ...queued, nodeDeliveryUnavailable: true }, queued2] })).toBe(queued2);
    expect(pickQueuedTask({ tasks: [done, queued2] })).toBe(queued2);
    // 含 running 的卡不出执行入口：multica 按 issue+agent 串行派发，第二任务发送时只会
    // 撞服务端串行守卫——入口层直接不给（与注释契约一致）。
    expect(pickQueuedTask({ tasks: [running, queued] })).toBeNull();
    expect(pickQueuedTask({ tasks: [task({ status: 'pending-unknown' }), queued] })).toBeNull();
    expect(pickQueuedTask({ tasks: [task({ status: 'cancelled' }), queued] })).toBe(queued);
    expect(pickQueuedTask({ tasks: [running] })).toBeNull();
  });

  it('pickLatestTerminalTask returns the first terminal task with a full local run link', () => {
    expect(pickLatestTerminalTask({ tasks: [] })).toBeNull();
    // 本地无链接的终态行（远程他端完成）不可回看。
    const remoteDone = task({ id: 'rd', status: 'completed' });
    const localFailed = task({ id: 'lf', status: 'failed', projectId: 'p', localTaskId: 't', runId: 'r' });
    const localDone = task({ id: 'ld', status: 'completed', projectId: 'p', localTaskId: 't2', runId: 'r2' });
    expect(pickLatestTerminalTask({ tasks: [remoteDone, localFailed, localDone] })).toBe(localFailed);
    // active 行不参与（即便带链接）。
    const queued = task({ id: 'q', status: 'queued', projectId: 'p', localTaskId: 't', runId: 'r' });
    expect(pickLatestTerminalTask({ tasks: [queued] })).toBeNull();
  });

  // 卡片主体跳转目标（内网初测反馈：进行中也要能跳会话）：running 带链接行（看现场）优先，
  // 否则最新带链接终态行（回看）；queued 恒无链接；他端 running（无链接）不构成目标。
  it('pickLocalRunTarget prefers a linked running row and falls back to the latest linked terminal row', () => {
    expect(pickLocalRunTarget({ tasks: [] })).toBeNull();
    const runningLinked = task({ id: 'rl', status: 'running', projectId: 'p1', localTaskId: 't1', runId: 'r1' });
    const runningRemote = task({ id: 'rr', status: 'running' });
    const terminalLinked = task({ id: 'tl', status: 'completed', projectId: 'p2', localTaskId: 't2', runId: 'r2' });
    const queuedLinked = task({ id: 'ql', status: 'queued', projectId: 'p3', localTaskId: 't3', runId: 'r3' });
    expect(pickLocalRunTarget({ tasks: [runningLinked, terminalLinked] })).toBe(runningLinked);
    expect(pickLocalRunTarget({ tasks: [runningRemote, terminalLinked] })).toBe(terminalLinked);
    expect(pickLocalRunTarget({ tasks: [queuedLinked] })).toBeNull();
  });
});

// 重新执行判定（issue 卡维度）：category 闭集 × 卡内 active task 真值表。
describe('canRerunIssueCard (rerun eligibility)', () => {
  it('allows rerun for backlog/todo/done/blocked/cancelled cards with no active task', () => {
    expect(RERUN_ELIGIBLE_ISSUE_CATEGORIES).toEqual(['backlog', 'todo', 'done', 'blocked', 'cancelled']);
    for (const category of RERUN_ELIGIBLE_ISSUE_CATEGORIES) {
      expect(canRerunIssueCard({ assigneeType: 'agent', statusCategory: category, tasks: [task({ status: 'completed' })] })).toBe(true);
      expect(canRerunIssueCard({ assigneeType: 'agent', statusCategory: category, tasks: [task({ status: 'failed' })] })).toBe(true);
      expect(canRerunIssueCard({ assigneeType: 'agent', statusCategory: category, tasks: [] })).toBe(true);
    }
  });

  it('rejects in_progress (issue 正被他端执行，multica 按 issue+agent 串行派发)', () => {
    expect(canRerunIssueCard({ assigneeType: 'agent', statusCategory: 'in_progress', tasks: [task({ status: 'completed' })] })).toBe(false);
  });

  it('rejects queued nodes even on done cards and respects active tasks', () => {
    expect(canRerunIssueCard({ assigneeType: 'agent', statusCategory: 'done', tasks: [task({ nodeDeliveryUnavailable: true })] })).toBe(false);
    expect(canRerunIssueCard({ assigneeType: 'agent', statusCategory: 'todo', tasks: [task({ status: 'queued' })] })).toBe(false);
    expect(canRerunIssueCard({ assigneeType: 'agent', statusCategory: 'done', tasks: [task({ status: 'completed' }), task({ status: 'running' })] })).toBe(false);
  });

  it('rejects unknown categories', () => {
    expect(canRerunIssueCard({ assigneeType: 'agent', statusCategory: 'unknown', tasks: [task({ status: 'completed' })] })).toBe(false);
  });
});

async function renderBoard(props: {
  issues?: RemoteIssueCardVm[] | null;
  directTasks?: RemoteTaskVm[];
  busyKey?: string | null;
  issueStale?: boolean;
  executionStale?: boolean;
  historyStale?: boolean;
  onPrepare?: (t: RemoteTaskVm) => void;
  onRerun?: (issueId: string) => void;
  onRemoveDirectTask?: (t: RemoteTaskVm) => void;
  onSelectRun?: (p: string, t: string, r: string) => void;
}) {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  const onPrepare = props.onPrepare ?? vi.fn();
  const onRerun = props.onRerun ?? vi.fn();
  const onRemoveDirectTask = props.onRemoveDirectTask ?? vi.fn();
  const onSelectRun = props.onSelectRun ?? vi.fn();
  const elementOf = (next: typeof props) => (
    <RemoteTaskBoard
      issues={next.issues === undefined ? [] : next.issues}
      directTasks={next.directTasks ?? []}
      busyKey={next.busyKey ?? null}
      issueStale={next.issueStale ?? false}
      executionStale={next.executionStale ?? false}
      historyStale={next.historyStale ?? false}
      onPrepare={onPrepare}
      onRerun={onRerun}
      onRemoveDirectTask={onRemoveDirectTask}
      onSelectRun={onSelectRun}
    />
  );
  await act(async () => {
    root.render(elementOf(props));
  });
  // 同一 root 的重渲染（模拟 后台刷新重绘），供展开状态持久性回归使用。
  const rerender = async (next: typeof props) => {
    await act(async () => {
      root.render(elementOf(next));
    });
  };
  return { container, rerender, onPrepare, onRerun, onRemoveDirectTask, onSelectRun };
}

describe('RemoteTaskBoard render', () => {
  it('reruns a blocked Agent issue by issue ID without any local task', async () => {
    const { container, onRerun } = await renderBoard({ issues: [issueCard({ issueId: 'never-seen', statusCategory: 'blocked', assigneeType: 'agent' })] });
    const rerun = container.querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]');
    expect(rerun).not.toBeNull();
    await act(async () => rerun!.click());
    expect(onRerun).toHaveBeenCalledWith('never-seen');
  });

  it('prepares a queued test on a blocked card, without rerun or readiness gating', async () => {
    const queued = task({ status: 'queued', kind: 'test', readiness: false });
    const { container, onPrepare } = await renderBoard({ issues: [issueCard({ statusCategory: 'blocked', assigneeType: 'agent', tasks: [queued] })] });
    const execute = container.querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]');
    expect(execute).not.toBeNull();
    await act(async () => execute!.click());
    expect(onPrepare).toHaveBeenCalledWith(queued);
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')).toBeNull();
  });

  it('prepares the first ordinary queued sibling even when a cloud node comes first', async () => {
    const node = task({ id: 'node', issueRef: 'issue-1', nodeDeliveryUnavailable: true, kind: 'test', readiness: true });
    const ordinary = task({ id: 'ordinary', issueRef: 'issue-1' });
    const card = issueCard({ tasks: [node, ordinary] });
    const { container, onPrepare, rerender } = await renderBoard({ issues: [card] });
    const execute = () => container.querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]');
    await act(async () => execute()!.click());
    expect(onPrepare).toHaveBeenCalledExactlyOnceWith(ordinary);
    expect(container.textContent).not.toContain('errors.multica.node-delivery-unavailable');
    expect(container.textContent).not.toContain('remote.taskManagement.readiness.ready');
    await rerender({ issues: [{ ...card, tasks: [node, ordinary, task({ status: 'running' })] }] });
    expect(execute()).toBeNull();
  });

  it('blocks done reruns with a queued node but preserves terminal navigation and ordinary reruns', async () => {
    const node = task({ id: 'node', issueRef: 'issue-1', nodeDeliveryUnavailable: true });
    const history = task({ id: 'old', status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r' });
    const ordinary = task({ issueRef: 'issue-1', kind: 'test', readiness: true });
    const card = issueCard({ statusCategory: 'done', tasks: [history, ordinary, node] });
    const { container, onSelectRun, rerender } = await renderBoard({ issues: [card] });
    const rerun = () => container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]');
    expect(rerun()).toBeNull();
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]')).toBeNull();
    expect(container.textContent).toContain('errors.multica.node-delivery-unavailable');
    expect(container.textContent).not.toContain('remote.taskManagement.readiness.ready');
    await act(async () => container.querySelector<HTMLButtonElement>('button')!.click());
    expect(onSelectRun).toHaveBeenCalledWith('p', 't', 'r');
    await rerender({ issues: [{ ...card, tasks: [history, ordinary, { ...node, status: 'completed' }] }] });
    expect(rerun()).not.toBeNull();
    expect(container.textContent).not.toContain('errors.multica.node-delivery-unavailable');
    expect(container.textContent).toContain('remote.taskManagement.readiness.ready');
  });

  it('explains unavailable queued nodes on issue and direct cards without hiding removal', async () => {
    const node = task({ nodeDeliveryUnavailable: true, kind: 'test', readiness: true });
    const { container, onRemoveDirectTask } = await renderBoard({
      issues: [issueCard({ tasks: [{ ...node, id: 'linked', issueRef: 'issue-1' }] })], directTasks: [node],
    });
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]')).toBeNull();
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')).toBeNull();
    expect(container.textContent?.match(/errors\.multica\.node-delivery-unavailable/g)).toHaveLength(2);
    expect(container.textContent).not.toContain('remote.taskManagement.readiness.ready');
    await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.removeTask"]')!.click());
    expect(onRemoveDirectTask).toHaveBeenCalledWith(node);
  });

  it('uses issue rerun, never old queued prepare, for done cards only', async () => {
    const card = issueCard({ statusCategory: 'done', tasks: [task({ id: 'old', kind: 'test', readiness: true }), task({ id: 'older' })] });
    const { container, rerender, onPrepare, onRerun } = await renderBoard({ issues: [card] });
    const action = (name: string) => container.querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.' + name + '"]');
    expect(action('executeTask')).toBeNull();
    expect(container.textContent).toContain('remote.taskManagement.readiness.ready');
    await act(async () => action('rerunTask')!.click());
    expect(onRerun).toHaveBeenCalledExactlyOnceWith(card.issueId);
    for (const guard of [{ busyKey: 'older' }, { issueStale: true }, { executionStale: true }, {}]) {
      stableMocks.readOnly = !Object.keys(guard).length;
      await rerender({ issues: [card], ...guard });
      expect(action('rerunTask')?.disabled).toBe(true);
    }
    stableMocks.readOnly = false;
    for (const blocker of [{ assigneeType: 'squad' }, ...['dispatched', 'running', 'pending-unknown'].map(status => ({ tasks: [...card.tasks, task({ status })] }))]) {
      await rerender({ issues: [{ ...card, ...blocker }] });
      expect(action('executeTask')).toBeNull();
      expect(action('rerunTask')).toBeNull();
    }
    expect(onPrepare).not.toHaveBeenCalled();
  });

  it('restores prepare only after a dispatched sibling ceases to block the issue', async () => {
    const queued = task({ id: 'q' });
    const card = issueCard({ statusCategory: 'blocked', tasks: [queued, task({ id: 'd', status: 'dispatched' })] });
    const { container, rerender } = await renderBoard({ issues: [card] });
    const action = 'button[aria-label="conversation.sidebar.remoteTasks.executeTask"]';
    expect(container.querySelector(action)).toBeNull();
    await rerender({ issues: [{ ...card, tasks: [queued] }] });
    expect(container.querySelector(action)).not.toBeNull();
  });

  it('reviews never rerun even if agent-assigned and fresh', async () => {
    const { container } = await renderBoard({ issues: [issueCard({ statusCategory: 'in_review', assigneeType: 'agent' })] });
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')).toBeNull();
  });

  it('offers neither operation for dispatched, even with a linked old run', async () => {
    const { container } = await renderBoard({ issues: [issueCard({ statusCategory: 'blocked', assigneeType: 'agent', tasks: [task({ status: 'dispatched' }), task({ id: 'old', status: 'failed', projectId: 'p', localTaskId: 't', runId: 'r' })] })] });
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]')).toBeNull();
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')).toBeNull();
  });
  it('renders five columns, without backlog or in_review cards', async () => {
    // 数据闭集 7 类（BOARD_COLUMNS 断言见 bucketIssuesByCategory 套件）；呈现层 5 列。
    const { container } = await renderBoard({
      issues: BOARD_COLUMNS.map((category) =>
        issueCard({ issueId: `i-${category}`, statusCategory: category, title: `Card-${category}` })),
    });
    expect(VISIBLE_BOARD_COLUMNS).toEqual(['todo', 'in_progress', 'done', 'blocked', 'cancelled']);
    expect(container.querySelector('.grid')?.classList.contains('2xl:grid-cols-5')).toBe(true);
    expect(container.querySelectorAll('section')).toHaveLength(5);
    expect(container.textContent).not.toContain('Card-in_review');
    for (const category of VISIBLE_BOARD_COLUMNS) {
      expect(container.textContent).toContain(`remote.taskManagement.issueStatus.${category}`);
    }
    // backlog 列不渲染：列头与 backlog 卡都不出场（issue 进入 todo 起可见）。
    expect(container.textContent).not.toContain('remote.taskManagement.issueStatus.backlog');
    expect(container.textContent).not.toContain('Card-backlog');
    expect(container.textContent).toContain('Card-cancelled');
  });

  it('shows the empty hint for every visible column when there are no cards', async () => {
    const { container } = await renderBoard({ issues: [] });
    // 每个可见列各一个空提示。
    expect(container.textContent?.match(/remote\.taskManagement\.column\.empty/g)?.length).toBe(5);
  });

  // 列头吸顶（内网初测反馈）：标题 + 数量行 sticky 在滚动区顶部，卡片从其下方滚过时被
  // 主题背景遮罩（真实滚动行为由浏览器实证；jsdom 固化类契约）。
  // 穿模修复（内网三测反馈）：sticky 吸附在滚动区内容顶边、裁剪在 padding box 顶边——
  // 容器顶部 padding 会形成卡片可穿的泳道。因此顶部留白由 header 自带 pt 承担
  // （pt-6/xl:pt-7 = 24/28px，静态视觉与旧容器 p-5/xl:p-6 + py-1 一致），吸顶时
  // 遮罩自滚动区 0px 满覆盖；配套契约见 page 套件「滚动容器无顶部 padding」。
  it('sticks every column header and the direct-zone header to the scroll top', async () => {
    const { container } = await renderBoard({
      issues: [issueCard({ statusCategory: 'todo', tasks: [task({ status: 'queued' })] })],
      directTasks: [task({ id: 'd', status: 'queued' })],
    });
    const headers = Array.from(container.querySelectorAll('section > header'));
    // 5 个可见列 + 直接任务区，全部吸顶。
    expect(headers.length).toBe(VISIBLE_BOARD_COLUMNS.length + 1);
    for (const header of headers) {
      expect(header.className).toContain('sticky');
      expect(header.className).toContain('top-0');
      expect(header.className).toContain('z-10');
      expect(header.className).toContain('bg-background');
      // 遮罩带：header 自带顶部内边距（页面容器已去 pt，见 page 套件）。
      expect(header.className).toContain('pt-6');
      expect(header.className).toContain('xl:pt-7');
    }
  });

  it('renders the sync-degraded notice only when issueStale is set', async () => {
    const degraded = await renderBoard({ issues: [], issueStale: true });
    expect(degraded.container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeTruthy();
    expect(degraded.container.textContent).toContain('remote.taskManagement.staleBoard');

    const healthy = await renderBoard({ issues: [], issueStale: false });
    expect(healthy.container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeNull();
  });

  it('gates dispatch on board freshness; targeted queued preparation requires fresh execution facts', async () => {
    const issues = [issueCard({ tasks: [task()] }), issueCard({ issueId: 'done', title: 'Linked stale session', statusCategory: 'done', tasks: [task({ status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r' })] })];
    const directTasks = [task({ id: 'direct' })];
    const { container, rerender, onSelectRun } = await renderBoard({ issueStale: true, issues, directTasks });
    const actions = () => Array.from(container.querySelectorAll<HTMLButtonElement>('button[aria-label]'));
    expect(actions().map(b => b.disabled)).toEqual([false, true, false, false]);
    await rerender({ executionStale: true, issues, directTasks });
    expect(actions().every(b => b.disabled)).toBe(true);
    const link = Array.from(container.querySelectorAll('button')).find(b => b.textContent?.includes('Linked stale session'))!;
    await act(async () => { link.click(); });
    expect(onSelectRun).toHaveBeenCalledWith('p', 't', 'r');
    await rerender({ issues: null, directTasks });
    expect(container.textContent).not.toContain('remote.taskManagement.column.empty');
    expect(container.textContent).toContain('remote.taskManagement.directTasks');
  });

  it('gates removing a terminal row on history, not on pending availability', async () => {
    const directTasks = [task({ id: 'local', status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r' })];
    const { container, rerender } = await renderBoard({ executionStale: true, directTasks });
    const button = () => container.querySelector<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.removeTask"]')!;
    expect(button().disabled).toBe(false);
    await rerender({ historyStale: true, directTasks });
    expect(button().disabled).toBe(true);
  });

  it('keeps read-only prepare navigation but disables rerun and removal', async () => {
    stableMocks.readOnly = true;
    const { container, onPrepare, onRerun, onRemoveDirectTask } = await renderBoard({ issues: [issueCard(), issueCard({ issueId: 'queued', tasks: [task({ id: 'q' })] })], directTasks: [task({ id: 'd' })] });
    const actions = Array.from(container.querySelectorAll<HTMLButtonElement>('button[aria-label]'));
    expect(actions).toHaveLength(4);
    expect(actions.map(action => action.disabled)).toEqual([true, false, false, true]);
    for (const action of actions) {
      await act(async () => action.click());
    }
    expect(onPrepare).toHaveBeenNthCalledWith(1, expect.objectContaining({ id: 'q' }));
    expect(onPrepare).toHaveBeenNthCalledWith(2, expect.objectContaining({ id: 'd' }));
    expect(onRerun).not.toHaveBeenCalled();
    expect(onRemoveDirectTask).not.toHaveBeenCalled();
  });

  it('renders no cancel entry anywhere (码灵对 issue 状态零写入：运行中任务无取消入口)', async () => {
    const { container } = await renderBoard({
      issues: [issueCard({ statusCategory: 'in_progress', tasks: [task({ id: 'r', status: 'running' })] })],
    });
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.cancelTask"]')).toBeNull();
  });

  it('renders a prepare button only for queued cards without a running sibling and forwards onPrepare', async () => {
    const onPrepare = vi.fn();
    const { container } = await renderBoard({
      onPrepare,
      issues: [
        issueCard({ issueId: 'i-q', statusCategory: 'todo', tasks: [task({ id: 'q', status: 'queued' })] }),
        issueCard({ issueId: 'i-r', statusCategory: 'in_progress', tasks: [task({ id: 'r', status: 'running' })] }),
        // running + queued 混合卡：同 issue 执行串行（multica 按 issue+agent 派发），不出执行入口。
        issueCard({
          issueId: 'i-mix', statusCategory: 'in_progress',
          tasks: [task({ id: 'mr', status: 'running' }), task({ id: 'mq', status: 'queued' })],
        }),
      ],
    });
    const prepareButtons = container.querySelectorAll('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]');
    expect(prepareButtons.length).toBe(1);
    await act(async () => { (prepareButtons[0] as HTMLButtonElement).click(); });
    expect(onPrepare).toHaveBeenCalledTimes(1);
    expect((onPrepare.mock.calls[0] as [RemoteTaskVm])[0].id).toBe('q');
  });

  // 跳转会话（内网初测反馈）：进行中的本地 run 可点击直达（看现场）；他端 running（无本地
  // 链接）不构成目标，落回最新带链接终态行（回看）。
  it('jumps from an in-progress card to its running local run, and from a remote-run card to the terminal run', async () => {
    const onSelectRun = vi.fn();
    const { container } = await renderBoard({
      onSelectRun,
      issues: [
        issueCard({
          issueId: 'i-run', statusCategory: 'in_progress', title: 'RunningCard',
          tasks: [task({ id: 'run', status: 'running', projectId: 'p1', localTaskId: 't1', runId: 'r1' })],
        }),
        issueCard({
          issueId: 'i-remote', statusCategory: 'in_progress', title: 'RemoteCard',
          tasks: [
            task({ id: 'rr', status: 'running' }),
            task({ id: 'old', status: 'completed', projectId: 'p2', localTaskId: 't2', runId: 'r2' }),
          ],
        }),
      ],
    });
    const runningBtn = Array.from(container.querySelectorAll('button')).find(
      (b) => (b.textContent ?? '').includes('RunningCard'),
    ) as HTMLButtonElement;
    expect(runningBtn).toBeTruthy();
    await act(async () => { runningBtn.click(); });
    expect(onSelectRun).toHaveBeenCalledWith('p1', 't1', 'r1');

    const remoteBtn = Array.from(container.querySelectorAll('button')).find(
      (b) => (b.textContent ?? '').includes('RemoteCard'),
    ) as HTMLButtonElement;
    expect(remoteBtn).toBeTruthy();
    onSelectRun.mockClear();
    await act(async () => { remoteBtn.click(); });
    expect(onSelectRun).toHaveBeenCalledWith('p2', 't2', 'r2');
  });

  it('makes a card with a local run link clickable → onSelectRun', async () => {
    const onSelectRun = vi.fn();
    const { container } = await renderBoard({
      onSelectRun,
      issues: [
        issueCard({
          issueId: 'i-c', statusCategory: 'done', title: 'DoneCard',
          tasks: [task({ id: 'c', status: 'completed', projectId: 'proj-1', localTaskId: 't-1', runId: 'r-1' })],
        }),
      ],
    });
    const btn = Array.from(container.querySelectorAll('button')).find(
      (b) => (b.textContent ?? '').includes('DoneCard'),
    ) as HTMLButtonElement;
    expect(btn).toBeTruthy();
    await act(async () => { btn.click(); });
    expect(onSelectRun).toHaveBeenCalledWith('proj-1', 't-1', 'r-1');
  });

  it('does not wrap a card without a local run link in a click handler', async () => {
    const { container } = await renderBoard({
      issues: [issueCard({ issueId: 'i-nl', statusCategory: 'todo', title: 'NoLink', tasks: [task({ id: 'q', status: 'queued' })] })],
    });
    const btn = Array.from(container.querySelectorAll('button')).find(
      (b) => (b.textContent ?? '').includes('NoLink'),
    );
    expect(btn).toBeUndefined();
    expect(container.textContent).toContain('NoLink');
  });

  it('renders the issue-kind badge for dev/test/bug but not for general', async () => {
    const { container } = await renderBoard({
      issues: [
        issueCard({ issueId: 'i-d', statusCategory: 'todo', kind: 'dev', tasks: [task({ status: 'queued' })] }),
        issueCard({ issueId: 'i-t', statusCategory: 'todo', kind: 'test', tasks: [task({ status: 'queued', readiness: true })] }),
        issueCard({ issueId: 'i-b', statusCategory: 'todo', kind: 'bug', tasks: [task({ status: 'queued' })] }),
        issueCard({ issueId: 'i-g', statusCategory: 'todo', kind: 'general', tasks: [task({ status: 'queued' })] }),
      ],
    });
    expect(container.textContent).toContain('remote.taskManagement.issueKind.dev');
    expect(container.textContent).toContain('remote.taskManagement.issueKind.test');
    expect(container.textContent).toContain('remote.taskManagement.issueKind.bug');
    expect(container.textContent).not.toContain('remote.taskManagement.issueKind.general');
  });

  it('marks a queued ready test task with the green ready badge and still allows execution', async () => {
    const onPrepare = vi.fn();
    const { container } = await renderBoard({
      issues: [
        issueCard({
          issueId: 'i-t', statusCategory: 'todo', tasks: [task({ id: 't', status: 'queued', kind: 'test', readiness: true })],
        }),
      ],
      onPrepare,
    });
    expect(container.textContent).toContain('remote.taskManagement.readiness.ready');
    expect(container.textContent).toContain('remote.taskManagement.readiness.readyHint');
    const claimBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]') as HTMLButtonElement;
    expect(claimBtn).toBeTruthy();
    expect(claimBtn.disabled).toBe(false);
    await act(async () => { claimBtn.click(); });
    expect(onPrepare).toHaveBeenCalledTimes(1);
  });

  it('shows no readiness badge for a not-ready test task (未就绪不再负向标记，执行入口照常)', async () => {
    const { container } = await renderBoard({
      issues: [
        issueCard({ issueId: 'i-t', statusCategory: 'todo', tasks: [task({ status: 'queued', kind: 'test', readiness: false })] }),
      ],
    });
    expect(container.textContent).not.toContain('remote.taskManagement.readiness');
  });

  it('only overlays a running badge for a real local run, never a task count', async () => {
    const { container } = await renderBoard({ issues: [issueCard({ tasks: [task({ status: 'running', projectId: 'p', localTaskId: 't', runId: 'r' }), task({ status: 'completed' })] })] });
    expect(container.textContent).toContain('conversation.sidebar.remoteTasks.status.running');
    expect(container.textContent).not.toContain('+1');
  });

  // DPMS 待回传徽标：issue 卡 dpmsLinkPending 时渲染红徽标 + 语义提示。
  it('renders the red DPMS badge with its hint on dpmsLinkPending cards', async () => {
    const { container } = await renderBoard({
      issues: [
        issueCard({ issueId: 'i-dpms', statusCategory: 'todo', dpmsLinkPending: true, tasks: [task({ status: 'queued' })] }),
        issueCard({ issueId: 'i-plain', statusCategory: 'todo', dpmsLinkPending: false, tasks: [task({ status: 'queued' })] }),
      ],
    });
    expect(container.textContent?.match(/remote\.taskManagement\.dpms\.badge/g)?.length).toBe(1);
    expect(container.textContent).toContain('remote.taskManagement.dpms.hint');
  });

  it('renders issue updatedAt in the local timezone, not raw UTC', async () => {
    const ts = '2026-08-06T02:30:00Z';
    const { container } = await renderBoard({
      issues: [issueCard({ issueId: 'i-ts', statusCategory: 'todo', updatedAt: ts, tasks: [task({ status: 'queued' })] })],
    });
    expect(container.textContent).toContain(formatLocalDateTime(ts));
    expect(container.textContent).not.toContain('2026-08-06T02:30:00Z');
  });

  // 两段式时间（内网初测反馈）：日期段恒显；时钟段默认 hidden、靠容器查询类在宽卡恢复——
  // 类名字面量必须存在（Tailwind 扫描），空格放时钟段内部保证两段显示时不粘连。
  it('renders card time as date + clock segments with a container-query clock', async () => {
    const ts = '2026-08-06T02:30:00Z';
    const { container } = await renderBoard({
      issues: [issueCard({ issueId: 'i-ts', statusCategory: 'todo', updatedAt: ts, tasks: [task({ status: 'queued' })] })],
    });
    const time = container.querySelector('[data-testid="issue-card-time"]') as HTMLElement | null;
    const clock = container.querySelector('[data-testid="issue-card-time-clock"]') as HTMLElement | null;
    expect(time).toBeTruthy();
    expect(clock).toBeTruthy();
    const parts = splitDateTimeParts(ts);
    expect(time?.textContent).toContain(parts.date);
    expect(clock?.textContent).toContain(parts.clock ?? '');
    expect(clock?.className).toContain('@[264px]:inline');
    expect(clock?.className).toContain('hidden');
    // 两段拼接（textContent）与完整本地时间一致：空格在时钟段内部，不靠 DOM 折叠。
    expect(`${time?.textContent ?? ''}`).toContain(formatLocalDateTime(ts));
  });

  // 列内分批呈现（内网初测反馈）：首屏每列 COLUMN_PAGE_SIZE 张，列底「加载更多」放一批；
  // 列头计数是总量。纯渲染窗口——不引入后端分页。
  describe('column chunked reveal (load more)', () => {
    function manyCards(count: number): RemoteIssueCardVm[] {
      return Array.from({ length: count }, (_, i) =>
        issueCard({ issueId: `i-${i}`, issueKey: `GB-${i + 1}`, statusCategory: 'todo', title: `Card-${String(i).padStart(2, '0')}` }));
    }
    const cardCount = (container: HTMLElement) =>
      container.querySelectorAll('[data-remote-issue-title="true"]').length;

    it(`renders only the first ${COLUMN_PAGE_SIZE} cards with a load-more button carrying the remaining count`, async () => {
      const { container } = await renderBoard({ issues: manyCards(23) });
      expect(COLUMN_PAGE_SIZE).toBe(10);
      expect(cardCount(container)).toBe(10);
      const loadMore = container.querySelector('[data-testid="column-load-more-todo"]') as HTMLButtonElement;
      expect(loadMore).toBeTruthy();
      // mock t 带 opts → `key|count`：剩余 13 张体现在按钮文案。
      expect(loadMore.textContent).toContain('remote.taskManagement.column.loadMore|13');
    });

    it('reveals the next batch per click and drops the button once all cards are visible', async () => {
      const { container } = await renderBoard({ issues: manyCards(23) });
      const first = container.querySelector('[data-testid="column-load-more-todo"]') as HTMLButtonElement;
      await act(async () => { first.click(); });
      expect(cardCount(container)).toBe(20);
      const second = container.querySelector('[data-testid="column-load-more-todo"]') as HTMLButtonElement;
      expect(second.textContent).toContain('remote.taskManagement.column.loadMore|3');
      await act(async () => { second.click(); });
      expect(cardCount(container)).toBe(23);
      expect(container.querySelector('[data-testid="column-load-more-todo"]')).toBeNull();
      // 全部展开后末张可见。
      expect(container.textContent).toContain('Card-22');
    });

    it('does not paginate columns within one page (其他列不受影响)', async () => {
      const { container } = await renderBoard({
        issues: [...manyCards(12), issueCard({ issueId: 'i-d1', statusCategory: 'done', title: 'Done-1' })],
      });
      expect(container.querySelector('[data-testid="column-load-more-done"]')).toBeNull();
      expect(container.textContent).toContain('Done-1');
      expect(container.querySelector('[data-testid="column-load-more-todo"]')).toBeTruthy();
    });

    it('keeps revealed batches across a refresh rerender with the same data (后台刷新不折叠)', async () => {
      const issues = manyCards(23);
      const { container, rerender } = await renderBoard({ issues });
      const loadMore = container.querySelector('[data-testid="column-load-more-todo"]') as HTMLButtonElement;
      await act(async () => { loadMore.click(); });
      expect(cardCount(container)).toBe(20);
      await rerender({ issues }); // 同数据重渲染（模拟后台刷新）
      expect(cardCount(container)).toBe(20);
      expect((container.querySelector('[data-testid="column-load-more-todo"]') as HTMLButtonElement).textContent).toContain('|3');
    });
  });

  it('never removes a mirrored issue, including one with terminal local history', async () => {
    const { container } = await renderBoard({ issues: [issueCard({ tasks: [task({ status: 'completed' })] })] });
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.removeTask"]')).toBeNull();
  });

  it('localizes built-in status keys but keeps custom names in the same column', async () => {
    const { container } = await renderBoard({ issues: [
      issueCard({ issueId: 'builtin', statusCategory: 'todo', status: 'todo', statusName: '待办' }),
      issueCard({ issueId: 'custom', statusCategory: 'todo', status: 'triage', statusName: 'Needs triage' }),
    ] });
    const column = Array.from(container.querySelectorAll('section')).find(section => section.querySelector('h2')?.textContent === 'remote.taskManagement.issueStatus.todo')!;
    expect(column.textContent).not.toContain('待办');
    expect(column.textContent?.match(/remote\.taskManagement\.issueStatus\.todo/g)).toHaveLength(1);
    expect(column.textContent).toContain('Needs triage');
  });

  it('shows assignees and custom status without a task, but only eligible Agent cards offer execution', async () => {
    const assignees = ['member', 'squad', null, 'unknown', 'agent'];
    const { container } = await renderBoard({ issues: assignees.map((type, i) => issueCard({ issueId: String(i), assigneeType: type, assigneeName: type && 'Name-' + i, status: 'custom-status', statusName: 'Custom status' })) });
    for (const label of ['member', 'squad', 'unassigned', 'other']) expect(container.textContent).toContain('remote.taskManagement.assignee.' + label);
    expect(container.textContent).not.toContain('remote.taskManagement.assignee.agent');
    expect(container.textContent).not.toContain('Name-4');
    expect(container.textContent).toContain('Name-1');
    expect(container.textContent).toContain('Custom status');
    expect(container.querySelectorAll('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]')).toHaveLength(1);
  });

  it('disables action buttons while the card is busy (busyKey = issue id or task id)', async () => {
    const { container } = await renderBoard({
      issues: [
        issueCard({
          issueId: 'i-busy', statusCategory: 'todo',
          tasks: [task({ id: 'busy-task', status: 'queued' })],
        }),
      ],
      busyKey: 'busy-task',
    });
    const prepareBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]') as HTMLButtonElement;
    expect(prepareBtn.disabled).toBe(true);
  });

  // 直接任务区：仅非空时展示；沿用 task 卡动作（执行/移出/回看），无 rerun。
  describe('direct tasks zone', () => {
    it('renders nothing when there are no direct tasks', async () => {
      const { container } = await renderBoard({ issues: [], directTasks: [] });
      expect(container.textContent).not.toContain('remote.taskManagement.directTasks');
    });

    it('keeps terminal history visible but does not remove a run without its complete locator', async () => {
      const rows = [
        task({ id: 'missing-project', status: 'completed', localTaskId: 't', runId: 'r' }),
        task({ id: 'missing-task', status: 'failed', projectId: 'p', runId: 'r' }),
        task({ id: 'blank-run', status: 'completed', projectId: 'p', localTaskId: 't', runId: '  ' }),
      ];
      const { container, onRemoveDirectTask } = await renderBoard({ directTasks: rows });
      const buttons = container.querySelectorAll<HTMLButtonElement>('button[aria-label="conversation.sidebar.remoteTasks.removeTask"]');
      expect(buttons).toHaveLength(rows.length);
      for (const remove of buttons) {
        expect(remove.disabled).toBe(true);
        await act(async () => remove.click());
      }
      expect(onRemoveDirectTask).not.toHaveBeenCalled();
    });

    it('renders the zone with prepare/remove actions and run navigation, but no rerun', async () => {
      const onPrepare = vi.fn();
      const onRemoveDirectTask = vi.fn();
      const onSelectRun = vi.fn();
      const { container } = await renderBoard({
        directTasks: [
          task({ id: 'd-run', status: 'queued', title: 'DirectRun', projectId: 'p', localTaskId: 't', runId: 'r' }),
          task({ id: 'd-term', status: 'completed', title: 'DirectDone', projectId: 'p', localTaskId: 't', runId: 'done' }),
        ],
        onPrepare,
        onRemoveDirectTask,
        onSelectRun,
      });
      expect(container.textContent).toContain('remote.taskManagement.directTasks');
      expect(container.textContent).toContain('DirectRun');
      expect(container.textContent).toContain('DirectDone');
      // 直接任务无 rerun 入口（rerun 只属于 issue 卡）。
      expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]')).toBeNull();

      const prepareBtn = container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]') as HTMLButtonElement;
      expect(prepareBtn).toBeTruthy();
      await act(async () => { prepareBtn.click(); });
      expect(onPrepare).toHaveBeenCalledWith(expect.objectContaining({ id: 'd-run' }));

      const removeButtons = container.querySelectorAll('button[aria-label="conversation.sidebar.remoteTasks.removeTask"]');
      expect(removeButtons.length).toBe(2);
      await act(async () => { (removeButtons[1] as HTMLButtonElement).click(); });
      expect(onRemoveDirectTask).toHaveBeenCalledWith(expect.objectContaining({ id: 'd-term' }));

      // 回看：queued 带本地链接 → 主体可点击进 run。
      const btn = Array.from(container.querySelectorAll('button')).find(
        (b) => (b.textContent ?? '').includes('DirectRun'),
      ) as HTMLButtonElement;
      expect(btn).toBeTruthy();
      await act(async () => { btn.click(); });
      expect(onSelectRun).toHaveBeenCalledWith('p', 't', 'r');
    });
  });
});
