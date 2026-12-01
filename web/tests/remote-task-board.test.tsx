/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot } from 'react-dom/client';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

// `t` 跨渲染稳定；返回 key 本身便于断言（列头/徽章/aria-label 都走 i18n key）。
// 带 opts（如 loadMore 的 { count }）时返回 `key|count`，供插值断言。
const stableMocks = vi.hoisted(() => ({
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
  useReadOnlyExperience: () => false,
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
  pickPrimaryTask,
  pickExecutableTask,
  pickLatestTerminalTask,
  pickLocalRunTarget,
  canRerunIssueCard,
  canRemoveIssueCard,
  hasActiveTask,
  visibleCardStatus,
  EXECUTABLE_ISSUE_CATEGORIES,
  RERUN_ELIGIBLE_ISSUE_CATEGORIES,
  ISSUE_CATEGORY_TONE,
  BOARD_COLUMNS,
  VISIBLE_BOARD_COLUMNS,
  COLUMN_PAGE_SIZE,
  REMOTE_STATUS_TONE,
  REMOTE_ISSUE_KIND_TONE,
} from '@/components/conversation/RemoteTaskBoard';
import type { RemoteIssueVm, RemoteTaskVm } from '@/types';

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

afterEach(() => {
  document.body.innerHTML = '';
});

// 纯函数分桶：issue 看板的接口层不变量（6 列正确 + 闭集外丢弃 + 保序 + 空输入）。
describe('bucketIssuesByCategory', () => {
  it('exposes exactly the 6 issue-category columns and returns empty buckets for empty input', () => {
    expect(BOARD_COLUMNS).toEqual(['backlog', 'todo', 'in_progress', 'blocked', 'done', 'cancelled']);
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

  it('drops cards whose category is outside the closed set (不出第 7 列的接口层兜底)', () => {
    const unknown = issueCard({ issueId: 'u', statusCategory: 'wat' });
    const missing = issueCard({ issueId: 'm', statusCategory: null });
    const todo = issueCard({ issueId: 't', statusCategory: 'todo' });
    const buckets = bucketIssuesByCategory([unknown, missing, todo]);
    expect(buckets.todo).toEqual([todo]);
    expect(Object.values(buckets).flat()).toEqual([todo]);
  });

  it('preserves insertion order within each bucket', () => {
    const a = issueCard({ issueId: 'a', statusCategory: 'done' });
    const b = issueCard({ issueId: 'b', statusCategory: 'done' });
    const c = issueCard({ issueId: 'c', statusCategory: 'blocked' });
    const buckets = bucketIssuesByCategory([c, a, b]);
    expect(buckets.done.map((x) => x.issueId)).toEqual(['a', 'b']);
    expect(buckets.blocked.map((x) => x.issueId)).toEqual(['c']);
  });
});

// 6 类 issue category → 看板词汇配色（待办池/已取消=灰、待办=蓝、进行中=黄、已阻塞=红、已完成=绿）。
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
    expect(Object.keys(REMOTE_STATUS_TONE).sort()).toEqual(['completed', 'failed', 'queued', 'running']);
  });

  // issue 卡主 task 状态徽标闭集：queued/completed 与列头重复，multica 直接流转 issue
  // 后与列位置矛盾（违和）——不渲染；running/failed 是列位置推不出的本地执行事实，保留。
  it('flags only running/failed as badge-visible on issue cards (queued/completed duplicate the column)', () => {
    expect(visibleCardStatus('running')).toBe(true);
    expect(visibleCardStatus('failed')).toBe(true);
    expect(visibleCardStatus('queued')).toBe(false);
    expect(visibleCardStatus('completed')).toBe(false);
    // 未知状态不渲染（前向兼容：新状态不猜文案）。
    expect(visibleCardStatus('cancelling')).toBe(false);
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
  it('pickPrimaryTask returns the first row (后端固定排序 running → queued → 终态倒序，首行即当前真相)', () => {
    expect(pickPrimaryTask({ tasks: [] })).toBeNull();
    const first = task({ id: 'a' });
    const second = task({ id: 'b' });
    expect(pickPrimaryTask({ tasks: [first, second] })).toBe(first);
  });

  it('pickExecutableTask returns the first queued task on a todo card and gates on running siblings', () => {
    expect(pickExecutableTask({ statusCategory: 'todo', tasks: [] })).toBeNull();
    const running = task({ id: 'r', status: 'running' });
    const queued = task({ id: 'q', status: 'queued' });
    const queued2 = task({ id: 'q2', status: 'queued' });
    const done = task({ id: 'd', status: 'completed' });
    expect(pickExecutableTask({ statusCategory: 'todo', tasks: [queued, queued2] })).toBe(queued);
    expect(pickExecutableTask({ statusCategory: 'todo', tasks: [done, queued2] })).toBe(queued2);
    // 含 running 的卡不出执行入口：multica 按 issue+agent 串行派发，第二任务发送时只会
    // 撞服务端串行守卫——入口层直接不给（与注释契约一致）。
    expect(pickExecutableTask({ statusCategory: 'todo', tasks: [running, queued] })).toBeNull();
    expect(pickExecutableTask({ statusCategory: 'todo', tasks: [running] })).toBeNull();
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

  // 执行门控闭集（内网初测反馈）：queued task 只在 issue 仍处 todo 时给执行入口——服务端
  // 生命周期 start→in_progress / complete→done / rerun→done 回 todo，非 todo 卡上执行会把
  // issue 写回 in_progress、覆盖 multica 上的手工流转。
  it('pickExecutableTask gates on the issue category closed set (非待办卡不出执行入口)', () => {
    expect(EXECUTABLE_ISSUE_CATEGORIES).toEqual(['todo']);
    const queued = task({ id: 'q', status: 'queued' });
    expect(pickExecutableTask({ statusCategory: 'todo', tasks: [queued] })).toBe(queued);
    for (const category of ['in_progress', 'done', 'cancelled', 'blocked', 'backlog']) {
      expect(pickExecutableTask({ statusCategory: category, tasks: [queued] })).toBeNull();
    }
    // category 缺失（理论不出场——后端闭集外已丢卡）不猜状态，不出入口。
    expect(pickExecutableTask({ statusCategory: null, tasks: [queued] })).toBeNull();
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
      expect(canRerunIssueCard({ statusCategory: category, tasks: [task({ status: 'completed' })] })).toBe(true);
      expect(canRerunIssueCard({ statusCategory: category, tasks: [task({ status: 'failed' })] })).toBe(true);
      expect(canRerunIssueCard({ statusCategory: category, tasks: [] })).toBe(true);
    }
  });

  it('rejects in_progress (issue 正被他端执行，multica 按 issue+agent 串行派发)', () => {
    expect(canRerunIssueCard({ statusCategory: 'in_progress', tasks: [task({ status: 'completed' })] })).toBe(false);
  });

  it('rejects cards containing any queued/running task regardless of category', () => {
    expect(canRerunIssueCard({ statusCategory: 'todo', tasks: [task({ status: 'queued' })] })).toBe(false);
    expect(canRerunIssueCard({ statusCategory: 'done', tasks: [task({ status: 'completed' }), task({ status: 'running' })] })).toBe(false);
  });

  it('rejects null category (后端闭集外已丢卡，理论不会出现——不猜状态)', () => {
    expect(canRerunIssueCard({ statusCategory: null, tasks: [task({ status: 'completed' })] })).toBe(false);
  });
});

// 移出与 active 判定。
describe('canRemoveIssueCard / hasActiveTask', () => {
  it('allows removal only for cards that contain at least one task', () => {
    expect(canRemoveIssueCard({ tasks: [] })).toBe(false);
    expect(canRemoveIssueCard({ tasks: [task()] })).toBe(true);
  });

  it('detects active (queued/running) tasks inside a card', () => {
    expect(hasActiveTask({ tasks: [task({ status: 'completed' })] })).toBe(false);
    expect(hasActiveTask({ tasks: [task({ status: 'failed' })] })).toBe(false);
    expect(hasActiveTask({ tasks: [] })).toBe(false);
    expect(hasActiveTask({ tasks: [task({ status: 'queued' })] })).toBe(true);
    expect(hasActiveTask({ tasks: [task({ status: 'running' })] })).toBe(true);
    expect(hasActiveTask({ tasks: [task({ status: 'completed' }), task({ status: 'running' })] })).toBe(true);
  });
});

async function renderBoard(props: {
  issues?: RemoteIssueVm[];
  directTasks?: RemoteTaskVm[];
  busyKey?: string | null;
  syncDegraded?: boolean;
  onPrepare?: (t: RemoteTaskVm) => void;
  onRerun?: (card: RemoteIssueVm, task: RemoteTaskVm) => void;
  onRemoveCard?: (card: RemoteIssueVm) => void;
  onRemoveDirectTask?: (t: RemoteTaskVm) => void;
  onSelectRun?: (p: string, t: string, r: string) => void;
}) {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  const onPrepare = props.onPrepare ?? vi.fn();
  const onRerun = props.onRerun ?? vi.fn();
  const onRemoveCard = props.onRemoveCard ?? vi.fn();
  const onRemoveDirectTask = props.onRemoveDirectTask ?? vi.fn();
  const onSelectRun = props.onSelectRun ?? vi.fn();
  const elementOf = (next: typeof props) => (
    <RemoteTaskBoard
      issues={next.issues ?? []}
      directTasks={next.directTasks ?? []}
      busyKey={next.busyKey ?? null}
      syncDegraded={next.syncDegraded ?? false}
      onPrepare={onPrepare}
      onRerun={onRerun}
      onRemoveCard={onRemoveCard}
      onRemoveDirectTask={onRemoveDirectTask}
      onSelectRun={onSelectRun}
    />
  );
  await act(async () => {
    root.render(elementOf(props));
  });
  // 同一 root 的重渲染（模拟 30s 刷新重绘），供展开状态持久性回归使用。
  const rerender = async (next: typeof props) => {
    await act(async () => {
      root.render(elementOf(next));
    });
  };
  return { container, rerender, onPrepare, onRerun, onRemoveCard, onRemoveDirectTask, onSelectRun };
}

describe('RemoteTaskBoard render', () => {
  it('renders the 5 visible column headers and hides the backlog column entirely (内网初测定版)', async () => {
    // 数据闭集仍 6 类（BOARD_COLUMNS 断言见 bucketIssuesByCategory 套件）；呈现层 5 列。
    const { container } = await renderBoard({
      issues: BOARD_COLUMNS.map((category) =>
        issueCard({ issueId: `i-${category}`, statusCategory: category, title: `Card-${category}` })),
    });
    expect(VISIBLE_BOARD_COLUMNS).toEqual(['todo', 'in_progress', 'blocked', 'done', 'cancelled']);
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
    // 5 列各一个空提示。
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

  it('renders the sync-degraded notice only when syncDegraded is set', async () => {
    const degraded = await renderBoard({ issues: [], syncDegraded: true });
    expect(degraded.container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeTruthy();
    expect(degraded.container.textContent).toContain('remote.taskManagement.staleBoard');

    const healthy = await renderBoard({ issues: [], syncDegraded: false });
    expect(healthy.container.querySelector('[data-testid="remote-board-sync-degraded"]')).toBeNull();
  });

  it('blocks status-dependent actions on stale cards but keeps local session navigation', async () => {
    const { container, onSelectRun } = await renderBoard({
      syncDegraded: true,
      issues: [issueCard({ tasks: [task()] }), issueCard({ issueId: 'done', title: 'Linked stale session', statusCategory: 'done', tasks: [task({ status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r' })] })],
      directTasks: [task({ id: 'direct' })],
    });
    const actions = Array.from(container.querySelectorAll<HTMLButtonElement>('button[aria-label]'));
    expect(actions.length).toBeGreaterThan(3);
    expect(actions.every(button => button.disabled)).toBe(true);
    const link = Array.from(container.querySelectorAll('button')).find(b => b.textContent?.includes('Linked stale session'))!;
    await act(async () => { link.click(); });
    expect(onSelectRun).toHaveBeenCalledWith('p', 't', 'r');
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

  // 执行门控（内网初测反馈）：multica 上把 issue 挪离 todo 后，残留的 queued task 不再给
  // 执行入口——本地执行会把 issue 写回 in_progress，覆盖远端手工流转。
  it('hides the prepare button when a queued task sits on a non-todo card', async () => {
    const { container } = await renderBoard({
      issues: [
        issueCard({ issueId: 'i-ip', statusCategory: 'in_progress', tasks: [task({ id: 'q1', status: 'queued' })] }),
        issueCard({ issueId: 'i-done', statusCategory: 'done', tasks: [task({ id: 'q2', status: 'queued' })] }),
        issueCard({ issueId: 'i-can', statusCategory: 'cancelled', tasks: [task({ id: 'q3', status: 'queued' })] }),
      ],
    });
    expect(container.querySelector('button[aria-label="conversation.sidebar.remoteTasks.executeTask"]')).toBeNull();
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

  // 主 task 状态徽标 + 任务数：同 issue 多 task 聚合的规模提示。
  it('renders the primary task status badge and a +N count for extra tasks', async () => {
    const { container } = await renderBoard({
      issues: [
        issueCard({
          issueId: 'i-m', statusCategory: 'todo',
          tasks: [
            task({ id: 'r', status: 'running' }),
            task({ id: 'q', status: 'queued' }),
            task({ id: 'c', status: 'completed' }),
          ],
        }),
      ],
    });
    // 主 task = 首行 running；+2 提示。
    expect(container.textContent).toContain('conversation.sidebar.remoteTasks.status.running');
    expect(container.textContent).toContain('+2');
  });

  // issue 卡状态徽标闭集（multica 状态同步后 queued/completed 与列头重复且挪列后矛盾）：
  // 待办/已完成卡不渲染状态徽标；进行中/失败卡保留（列位置推不出的本地执行事实）。
  it('omits the status badge on queued/completed issue cards but keeps it for running/failed', async () => {
    const { container } = await renderBoard({
      issues: [
        issueCard({ issueId: 'i-q', statusCategory: 'todo', tasks: [task({ id: 'q', status: 'queued' })] }),
        issueCard({ issueId: 'i-c', statusCategory: 'done', tasks: [task({ id: 'c', status: 'completed' })] }),
        issueCard({ issueId: 'i-r', statusCategory: 'in_progress', tasks: [task({ id: 'r', status: 'running' })] }),
        issueCard({ issueId: 'i-f', statusCategory: 'blocked', tasks: [task({ id: 'f', status: 'failed' })] }),
      ],
    });
    expect(container.textContent).not.toContain('conversation.sidebar.remoteTasks.status.queued');
    expect(container.textContent).not.toContain('conversation.sidebar.remoteTasks.status.completed');
    expect(container.textContent).toContain('conversation.sidebar.remoteTasks.status.running');
    expect(container.textContent).toContain('conversation.sidebar.remoteTasks.status.failed');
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

  // rerun 产生的新任务（queued + rerunOfTaskId）渲染「重新执行」徽标（multica 归组语义的看板投影）。
  it('renders the rerun badge on a queued task carrying rerun lineage, not on plain queued tasks', async () => {
    const { container } = await renderBoard({
      issues: [
        issueCard({ issueId: 'i-n', statusCategory: 'todo', tasks: [task({ id: 'n', status: 'queued', rerunOfTaskId: 'src-1' })] }),
        issueCard({ issueId: 'i-p', statusCategory: 'todo', tasks: [task({ id: 'p', status: 'queued' })] }),
      ],
    });
    expect(container.textContent?.match(/conversation\.sidebar\.remoteTasks\.rerunBadge/g)?.length).toBe(1);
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
    function manyCards(count: number): RemoteIssueVm[] {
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

    it('keeps revealed batches across a refresh rerender with the same data (30s 刷新不折叠)', async () => {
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

  it('renders a remove button per card and forwards onRemoveCard', async () => {
    const onRemoveCard = vi.fn();
    const { container } = await renderBoard({
      issues: [
        issueCard({ issueId: 'i-a', statusCategory: 'todo', tasks: [task({ status: 'queued' })] }),
        issueCard({ issueId: 'i-b', statusCategory: 'done', tasks: [task({ status: 'completed' })] }),
      ],
      onRemoveCard,
    });
    const removeButtons = container.querySelectorAll(
      'button[aria-label="conversation.sidebar.remoteTasks.removeTask"]',
    );
    expect(removeButtons.length).toBe(2);
    await act(async () => { (removeButtons[1] as HTMLButtonElement).click(); });
    expect(onRemoveCard).toHaveBeenCalledTimes(1);
    expect((onRemoveCard.mock.calls[0] as [RemoteIssueVm])[0].issueId).toBe('i-b');
  });

  it('renders a rerun button only for eligible cards with a local terminal task and forwards onRerun', async () => {
    const onRerun = vi.fn();
    const { container } = await renderBoard({
      issues: [
        // done + 终态带本地链接 → 有入口。
        issueCard({
          issueId: 'i-ok', statusCategory: 'done',
          tasks: [task({ id: 'c', status: 'completed', projectId: 'p', localTaskId: 't', runId: 'r' })],
        }),
        // in_progress（他端执行）→ 无入口。
        issueCard({
          issueId: 'i-ip', statusCategory: 'in_progress',
          tasks: [task({ id: 'f', status: 'failed', projectId: 'p', localTaskId: 't', runId: 'r' })],
        }),
        // active 卡 → 无入口。
        issueCard({ issueId: 'i-q', statusCategory: 'todo', tasks: [task({ status: 'queued' })] }),
        // 无本地链接的终态 → 无 rerun 目标。
        issueCard({ issueId: 'i-nl', statusCategory: 'done', tasks: [task({ status: 'completed' })] }),
      ],
      onRerun,
    });
    const rerunButtons = container.querySelectorAll('button[aria-label="conversation.sidebar.remoteTasks.rerunTask"]');
    expect(rerunButtons.length).toBe(1);
    await act(async () => { (rerunButtons[0] as HTMLButtonElement).click(); });
    expect(onRerun).toHaveBeenCalledTimes(1);
    const [card, taskArg] = onRerun.mock.calls[0] as [RemoteIssueVm, RemoteTaskVm];
    expect(card.issueId).toBe('i-ok');
    expect(taskArg.id).toBe('c');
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

    it('renders the zone with prepare/remove actions and run navigation, but no rerun', async () => {
      const onPrepare = vi.fn();
      const onRemoveDirectTask = vi.fn();
      const onSelectRun = vi.fn();
      const { container } = await renderBoard({
        directTasks: [
          task({ id: 'd-run', status: 'queued', title: 'DirectRun', projectId: 'p', localTaskId: 't', runId: 'r' }),
          task({ id: 'd-term', status: 'completed', title: 'DirectDone' }),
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
