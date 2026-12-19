import { useMemo, useState } from 'react';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { Loader2, Play, RotateCcw, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Card, CardContent } from '@/components/ui/card';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { useOverflowTooltip } from '@/hooks/useOverflowTooltip';
import { cn } from '@/lib/utils';
import { formatLocalDateTime, splitDateTimeParts } from '@/lib/datetime';
import type { RemoteIssueCard as RemoteIssueCardVm, RemoteTaskVm } from '../../types';

/** The workspace issue mirror owns card identity and columns. Tasks only supply local actions. */
export const BOARD_COLUMNS = ['backlog', 'todo', 'in_progress', 'in_review', 'done', 'blocked', 'cancelled'] as const;
export type BoardColumnCategory = (typeof BOARD_COLUMNS)[number];

export const VISIBLE_BOARD_COLUMNS: readonly BoardColumnCategory[] = BOARD_COLUMNS.filter(
  (category) => category !== 'backlog' && category !== 'in_review',
);

// Limit mounted cards independently of the network page size.
export const COLUMN_PAGE_SIZE = 10;

/// 卡内时间两段式显隐（内网初测反馈）：日期段恒显；时钟段挂在卡片内容容器上做 CSS 容器
/// 查询——容器 ≥264px 显示完整时间，更窄只显示日期（无 JS 测量、无重渲染）。类名字符串
/// 必须以字面量出现在源码里供 Tailwind 扫描，故收拢为模块常量。
const CARD_TIME_CLOCK_VISIBLE_CLASS = '@[264px]:inline';

/// 两段式时间的公共渲染（issue 卡 `updatedAt` / 直接任务卡 `lastActivityAt` 共用）：
/// 悬停 Tooltip 给完整本地时间（截断/降级内容的全文提示，ui-interaction §9）。
function CardTimeText({ value, testId }: { value: string; testId: string }) {
  const parts = splitDateTimeParts(value);
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span
          data-testid={testId}
          className="ml-auto shrink-0 whitespace-nowrap text-[10px] tabular-nums text-muted-foreground"
        >
          <span>{parts.date}</span>
          {parts.clock && (
            /* 空格放在时钟段内部：时钟隐藏（display:none）时随段一起消失，显示时与日期段
               以空格相连（textContent 与视觉都与 formatLocalDateTime 的完整输出一致）。 */
            <span data-testid={`${testId}-clock`} className={cn('hidden', CARD_TIME_CLOCK_VISIBLE_CLASS)}>
              {` ${parts.clock}`}
            </span>
          )}
        </span>
      </TooltipTrigger>
      <TooltipContent side="top" className="text-xs">{formatLocalDateTime(value)}</TooltipContent>
    </Tooltip>
  );
}

export const ISSUE_CATEGORY_TONE: Record<BoardColumnCategory, string> = {
  backlog: 'border-transparent bg-muted text-muted-foreground',
  todo: 'border-transparent bg-sky-500/15 text-sky-600 dark:text-sky-300',
  in_progress: 'border-transparent bg-amber-500/15 text-amber-600 dark:text-amber-300',
  in_review: 'border-transparent bg-violet-500/15 text-violet-600 dark:text-violet-300',
  blocked: 'border-transparent bg-destructive/15 text-destructive',
  done: 'border-transparent bg-emerald-500/15 text-emerald-600 dark:text-emerald-300',
  cancelled: 'border-transparent bg-muted text-muted-foreground',
};

export const REMOTE_STATUS_TONE: Record<string, string> = {
  dispatched: 'border-transparent bg-muted text-muted-foreground',
  queued: 'border-transparent bg-muted text-muted-foreground',
  running: 'border-transparent bg-amber-500/15 text-amber-600 dark:text-amber-300',
  completed: 'border-transparent bg-emerald-500/15 text-emerald-600 dark:text-emerald-300',
  failed: 'border-transparent bg-destructive/15 text-destructive',
};

/// 工作项类型徽标：只有 dev/test/bug 渲染（story dev/test 拆分）。
///
/// `general` 与无类型任务不渲染——对齐来源自有 views 的 `hideGeneral` 惯例，降低噪音；
/// 闭集外的未知值同样不渲染（版本前向兼容：新类型不猜文案）。
export const REMOTE_ISSUE_KINDS = ['dev', 'test', 'bug'] as const;
export type RemoteIssueKind = (typeof REMOTE_ISSUE_KINDS)[number];

/// 工作项类型 → 徽标色调（与 `ISSUE_CATEGORY_TONE` 同款 token 风格：语义色调 + 明暗双主题变体）。
/// dev = 开发（sky）、test = 测试（violet）、bug = 缺陷（destructive，与 blocked 同色系）。
export const REMOTE_ISSUE_KIND_TONE: Record<RemoteIssueKind, string> = {
  dev: 'border-transparent bg-sky-500/15 text-sky-600 dark:text-sky-300',
  test: 'border-transparent bg-violet-500/15 text-violet-600 dark:text-violet-300',
  bug: 'border-transparent bg-destructive/15 text-destructive',
};

/// 纯函数：中立 `kind` → 可渲染的类型徽标（不可渲染返回 null）。
/// 导出供单测固化「哪些类型渲染徽标」这一接口层验收。
export function visibleIssueKind(kind: string | null): RemoteIssueKind | null {
  return REMOTE_ISSUE_KINDS.find((value) => value === kind) ?? null;
}

/// 就绪展示谓词（正向确认——取代 §12.42「未就绪」负向提醒的产品决策：开发任务已完成的
/// 测试任务才值得被显著标出，更符合用户直觉）：test 且 `readiness === true` 渲染绿色
/// 「已就绪」徽标。未就绪 / 非 test / 缺失（旧 server 两字段皆 null）→ 无徽标（无信号不标）。
/// 仍不阻断执行（入口照常可用）。导出供单测固化「哪些任务渲染已就绪徽标」这一接口层契约。
export function isTaskReady(task: Pick<RemoteTaskVm, 'kind' | 'readiness'>): boolean {
  return task.kind === 'test' && task.readiness === true;
}

// Fail closed on new upstream states; only known terminal rows cannot occupy an issue.
export function hasBlockingTask(card: Pick<RemoteIssueCardVm, 'tasks'>, allowQueued: boolean) {
  return card.tasks.some(({ status }) => !(status === 'completed' || status === 'failed' || status === 'cancelled' || (allowQueued && status === 'queued')));
}

export const NODE_DELIVERY_UNAVAILABLE_KEY = 'errors.multica.node-delivery-unavailable';

export function canPrepareRemoteTask(task: RemoteTaskVm) {
  return task.status === 'queued' && !task.nodeDeliveryUnavailable;
}

function isUnavailableQueuedNode(task: RemoteTaskVm) {
  return task.status === 'queued' && task.nodeDeliveryUnavailable === true;
}

export function pickQueuedTask(card: Pick<RemoteIssueCardVm, 'tasks'>): RemoteTaskVm | null {
  if (hasBlockingTask(card, true)) return null;
  return card.tasks.find(canPrepareRemoteTask) ?? null;
}

/// 纯函数：卡内最新带本地链接的终态 task（只用于回看）。终态行按 completed_at
/// 倒序传入（后端保证），带本地 run 链接者优先——本地无会话的终态行（远程他端完成）
/// 不可回看。导出供单测固化选取规则。
export function pickLatestTerminalTask(card: Pick<RemoteIssueCardVm, 'tasks'>): RemoteTaskVm | null {
  return (
    card.tasks.find(
      (task) =>
        (task.status === 'completed' || task.status === 'failed')
        && task.projectId && task.localTaskId && task.runId,
    ) ?? null
  );
}

/// 纯函数：卡片主体点击的跳转目标（内网初测反馈：进行中也要能跳会话）。优先级：卡内带
/// 本地链接的 running run（本地启动的执行中任务——看现场；running 行在 board VM 构造时即
/// 携带链接，见 vm.rs `from_active_run`；同 issue 执行串行故至多一行 running）＞ 最新带本地
/// 链接的终态 run（回看，pickLatestTerminalTask）。queued 行恒无链接；他端执行的 running 行
/// （无本地链接）不构成目标，落回终态回看。导出供单测固化优先级规则。
export function pickLocalRunTarget(card: Pick<RemoteIssueCardVm, 'tasks'>): RemoteTaskVm | null {
  return (
    card.tasks.find(
      (task) => task.status === 'running' && task.projectId && task.localTaskId && task.runId,
    ) ?? pickLatestTerminalTask(card)
  );
}

export const RERUN_ELIGIBLE_ISSUE_CATEGORIES = ['backlog', 'todo', 'done', 'blocked', 'cancelled'] as const;

export function canRerunIssueCard(card: Pick<RemoteIssueCardVm, 'tasks' | 'statusCategory' | 'assigneeType'>): boolean {
  return card.assigneeType === 'agent'
    && (RERUN_ELIGIBLE_ISSUE_CATEGORIES as readonly string[]).includes(card.statusCategory ?? '')
    // Done may bypass ordinary queued rows, but never dispatch around a queued cloud node.
    && !hasBlockingTask(card, card.statusCategory === 'done' && !card.tasks.some(isUnavailableQueuedNode));
}

export function bucketIssuesByCategory(issues: RemoteIssueCardVm[]): Record<BoardColumnCategory, RemoteIssueCardVm[]> {
  const buckets: Record<BoardColumnCategory, RemoteIssueCardVm[]> = {
    backlog: [],
    todo: [],
    in_progress: [],
    in_review: [],
    blocked: [],
    done: [],
    cancelled: [],
  };
  for (const card of issues) {
    const category = card.statusCategory;
    if ((BOARD_COLUMNS as readonly string[]).includes(category ?? '')) {
      buckets[category as BoardColumnCategory].push(card);
    }
  }
  for (const column of Object.values(buckets)) column.sort((a, b) => a.position - b.position);
  return buckets;
}

interface RemoteTaskBoardProps {
  issues: RemoteIssueCardVm[] | null;
  directTasks: RemoteTaskVm[];
  busyKey: string | null;
  issueStale: boolean;
  executionStale: boolean;
  historyStale: boolean;
  onPrepare: (task: RemoteTaskVm) => void;
  onRerun: (issueId: string) => void;
  /// 移出直接任务（原语义：终态真删除 / active 视图隐藏）。
  onRemoveDirectTask: (task: RemoteTaskVm) => void;
  /// 卡片主体（或带本地链接的终态 task 行）点击 → 直达本地 conversation-run。
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
}

export function RemoteTaskBoard({
  issues,
  directTasks,
  busyKey,
  issueStale,
  executionStale,
  historyStale,
  onPrepare,
  onRerun,
  onRemoveDirectTask,
  onSelectRun,
}: RemoteTaskBoardProps) {
  const { t } = useTranslation();
  const buckets = useMemo(() => issues && bucketIssuesByCategory(issues), [issues]);
  // 列内已展开的追加批数（分批呈现）：展开量只由用户「加载更多」点击推进；后台刷新重渲染
  // 不折叠已展开的列（data-loading §6：后台刷新不打断用户展开状态）；切换 workspace 由容器
  // `key` 重挂本组件自然重置。
  const [revealExtra, setRevealExtra] = useState<Partial<Record<BoardColumnCategory, number>>>({});

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4">
      {buckets && issueStale && (
        /* 同步降级提示（设计 §3.5-4）：本轮同步失败，板面为上一轮成功快照——不降级、
           不淘汰、不跳列；一行轻量提示，下一 tick 自动重试。 */
        <p
          data-testid="remote-board-sync-degraded"
          className="mt-5 shrink-0 rounded-md border border-dashed border-border/60 px-3 py-1.5 text-xs text-muted-foreground xl:mt-6"
        >
          {t('remote.taskManagement.staleBoard')}
        </p>
      )}
      {buckets && <div className="grid min-h-0 flex-1 grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3 2xl:grid-cols-5">
        {VISIBLE_BOARD_COLUMNS.map((category) => {
          const colCards = buckets[category];
          const visibleCount = COLUMN_PAGE_SIZE + (revealExtra[category] ?? 0);
          const visibleCards = colCards.slice(0, visibleCount);
          const remaining = colCards.length - visibleCards.length;
          return (
            <section key={category} className="flex min-h-0 min-w-0 flex-col gap-2">
              {/* 列头吸顶（内网初测反馈）：标题 + 数量行与工具条同为固定元素——sticky 在页面
                  滚动区顶部，主题背景遮罩滚过的卡片；纯 CSS（合成器路径），无 JS 滚动监听。
                  穿模修复（内网三测反馈）：顶部留白由 header 自带 pt 承担（页面容器已去 pt），
                  吸顶时遮罩自滚动区 0px 满覆盖，卡片无处可穿。 */}
              <header className="sticky top-0 z-10 flex items-center justify-between gap-2 bg-background px-1 pt-6 pb-1 xl:pt-7">
                <h2 className="truncate text-sm font-semibold tracking-tight text-foreground">
                  {t(`remote.taskManagement.issueStatus.${category}`)}
                </h2>
                <Badge
                  variant="outline"
                  className={cn('h-5 shrink-0 px-1.5 text-[11px] leading-none', ISSUE_CATEGORY_TONE[category])}
                >
                  {colCards.length}
                </Badge>
              </header>
              <div className="space-y-2">
                {colCards.length > 0 ? (
                  <>
                    {visibleCards.map((card) => (
                      <RemoteIssueCard
                        key={card.issueId}
                        card={card}
                        issueStale={issueStale}
                        executionStale={executionStale}
                        busy={busyKey === card.issueId || card.tasks.some((task) => task.id === busyKey)}
                        onPrepare={onPrepare}
                        onRerun={onRerun}
                        onSelectRun={onSelectRun}
                        t={t}
                      />
                    ))}
                    {remaining > 0 && (
                      /* 加载更多（分批呈现）：列底追加一批；列头计数是总量，不受展开量影响。 */
                      <Button
                        variant="ghost"
                        size="sm"
                        className="h-7 w-full justify-center px-2 text-[11px] text-muted-foreground"
                        data-testid={`column-load-more-${category}`}
                        onClick={() =>
                          setRevealExtra((prev) => ({
                            ...prev,
                            [category]: (prev[category] ?? 0) + COLUMN_PAGE_SIZE,
                          }))
                        }
                      >
                        {t('remote.taskManagement.column.loadMore', { count: remaining })}
                      </Button>
                    )}
                  </>
                ) : (
                  <p className="rounded-md border border-dashed border-border/60 px-3 py-6 text-center text-[11px] text-muted-foreground">
                    {t('remote.taskManagement.column.empty')}
                  </p>
                )}
              </div>
            </section>
          );
        })}
      </div>}
      {directTasks.length > 0 && (
        /* 直接任务区（设计 §7.2）：5 列下方独立分区，仅非空时展示——沿用 task 卡片动作
           （执行 / 移出 / 回看），无 issue 关联故无 rerun。 */
        <section className="flex shrink-0 flex-col gap-2">
          {/* 与列头同款吸顶（含自带 pt，见列头注释）：滚到直接任务区时接棒固定（grid 区结束后才轮到本区，不与列头同屏碰撞）。 */}
          <header className="sticky top-0 z-10 flex items-center justify-between gap-2 bg-background px-1 pt-6 pb-1 xl:pt-7">
            <h2 className="truncate text-sm font-semibold tracking-tight text-foreground">
              {t('remote.taskManagement.directTasks')}
            </h2>
            <Badge variant="outline" className="h-5 shrink-0 px-1.5 text-[11px] leading-none">
              {directTasks.length}
            </Badge>
          </header>
          <div className="space-y-2">
            {directTasks.map((task) => (
              <DirectTaskCard
                key={task.id}
                task={task}
                stale={task.status === 'completed' || task.status === 'failed' ? historyStale : executionStale}
                busy={busyKey === task.id}
                onPrepare={onPrepare}
                onRemove={onRemoveDirectTask}
                onSelectRun={onSelectRun}
                t={t}
              />
            ))}
          </div>
        </section>
      )}
    </div>
  );
}

type TranslationFn = ReturnType<typeof useTranslation>['t'];

/// 标题截断全文（ui-interaction §9）hook 的公共提取：卡片主体悬停显示被截断全名，
/// 仅真实溢出时弹出；操作按钮在命中区之外。
function useTitleOverflowTooltip() {
  return useOverflowTooltip<HTMLDivElement>();
}

function titleTooltipTriggerEvents(hooks: ReturnType<typeof useTitleOverflowTooltip>) {
  return {
    onFocus: hooks.handleTooltipFocus,
    onBlur: hooks.hideTooltip,
    onPointerLeave: hooks.hideTooltip,
  };
}

function NodeDeliveryHint({ t }: { t: TranslationFn }) {
  return <p className="mt-1 break-words text-[11px] text-muted-foreground">{t(NODE_DELIVERY_UNAVAILABLE_KEY)}</p>;
}

function RemoteIssueCard({
  card,
  busy,
  issueStale,
  executionStale,
  onPrepare,
  onRerun,
  onSelectRun,
  t,
}: {
  card: RemoteIssueCardVm;
  busy: boolean;
  issueStale: boolean;
  executionStale: boolean;
  onPrepare: (task: RemoteTaskVm) => void;
  onRerun: (issueId: string) => void;
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
  t: TranslationFn;
}) {
  const readOnly = useReadOnlyExperience();
  const queued = pickQueuedTask(card);
  const executable = card.statusCategory === 'done' ? null : queued;
  // 点击跳转目标（内网初测反馈）：优先 running 带链接（看现场），否则最新终态带链接（回看）。
  const localRunTarget = pickLocalRunTarget(card);
  const canRerun = canRerunIssueCard(card);
  const dispatchTodo = card.statusCategory === 'todo';
  const dispatchLabel = t(dispatchTodo ? 'conversation.sidebar.remoteTasks.executeTask' : 'conversation.sidebar.remoteTasks.rerunTask');
  const issueKind = visibleIssueKind(card.kind);
  const showNodeDeliveryHint = !executable && !canRerun && card.tasks.some(isUnavailableQueuedNode);
  const ready = !showNodeDeliveryHint && queued !== null && isTaskReady(queued);
  const assignee = card.assigneeType;
  const assigneeKey = assignee === 'agent' || assignee === 'member' || assignee === 'squad' ? assignee : assignee ? 'other' : 'unassigned';
  const builtin = BOARD_COLUMNS.find(category => category === card.status);
  // The localized column header already names a matching built-in status.
  const statusLabel = builtin === card.statusCategory ? null
    : builtin ? t(`remote.taskManagement.issueStatus.${builtin}`) : card.statusName;
  const readyHint = t('remote.taskManagement.readiness.readyHint');
  const dpmsHint = t('remote.taskManagement.dpms.hint');

  // 卡片主体点击 → 跳转本地 run：优先 running（看现场），否则最新终态（回看）；无本地链接
  // （纯 queued / 他端执行且无终态链接）不绑点击。
  const clickable = localRunTarget !== null;

  const titleTooltip = useTitleOverflowTooltip();
  const triggerEvents = titleTooltipTriggerEvents(titleTooltip);

  const content = (
    <div className="space-y-1.5">
      <div className="flex min-w-0 items-baseline gap-1.5">
        {card.issueKey && (
          <span className="max-w-[45%] shrink-0 truncate text-[11px] font-medium tabular-nums text-muted-foreground">
            {card.issueKey}
          </span>
        )}
        <div
          ref={titleTooltip.valueRef}
          data-remote-issue-title="true"
          className="truncate text-[13px] font-medium leading-snug text-foreground"
        >
          {card.title}
        </div>
      </div>
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        {assignee !== 'agent' && (
          <span className="break-all text-[11px] text-muted-foreground">
            {t(`remote.taskManagement.assignee.${assigneeKey}`)}{card.assigneeName && <> · {card.assigneeName}</>}
          </span>
        )}
        {statusLabel && (
          <Badge variant="outline" className="h-auto max-w-full whitespace-normal break-all px-1 text-[10px]">
            {statusLabel}
          </Badge>
        )}
        {issueKind && (
          <Badge
            variant="outline"
            className={cn('h-4 shrink-0 px-1 text-[10px] leading-none', REMOTE_ISSUE_KIND_TONE[issueKind])}
          >
            {t(`remote.taskManagement.issueKind.${issueKind}`)}
          </Badge>
        )}
        {localRunTarget?.status === 'running' && (
          <Badge variant="outline" className={cn('h-4 shrink-0 px-1 text-[10px]', REMOTE_STATUS_TONE.running)}>
            {t('conversation.sidebar.remoteTasks.status.running')}
          </Badge>
        )}
        {card.dpmsLinkPending && (
          /* 待回传 DPMS（红色提醒）：该 issue 需要创建 DPMS 系统需求且 story 关联尚未回传——
             回传成功后徽标自动消失（语义经 Tooltip 说明）。 */
          <Tooltip>
            <TooltipTrigger asChild>
              <Badge
                variant="outline"
                className={cn(
                  'h-4 shrink-0 px-1 text-[10px] leading-none',
                  'border-transparent bg-destructive/15 text-destructive',
                )}
              >
                {t('remote.taskManagement.dpms.badge')}
              </Badge>
            </TooltipTrigger>
            <TooltipContent side="top" className="text-xs">{dpmsHint}</TooltipContent>
          </Tooltip>
        )}
        {ready && (
          /* 已就绪（正向确认）：可执行的 test 任务且对应开发任务已完成——绿色让可执行的
             任务更显著；语义经 Tooltip 说明，不阻断任何入口。 */
          <Tooltip>
            <TooltipTrigger asChild>
              <Badge
                variant="outline"
                className={cn(
                  'h-4 shrink-0 px-1 text-[10px] leading-none',
                  'border-transparent bg-emerald-500/15 text-emerald-600 dark:text-emerald-300',
                )}
              >
                {t('remote.taskManagement.readiness.ready')}
              </Badge>
            </TooltipTrigger>
            <TooltipContent side="top" className="text-xs">{readyHint}</TooltipContent>
          </Tooltip>
        )}
        {card.updatedAt && <CardTimeText value={card.updatedAt} testId="issue-card-time" />}
      </div>
    </div>
  );

  return (
    <Card className={cn('gap-2 py-2.5 shadow-none', busy && 'pointer-events-none opacity-60')}>
      <CardContent className="@container px-3">
        <div className="flex items-center gap-1.5">
          <div className="min-w-0 flex-1">
            <Tooltip open={titleTooltip.tooltipOpen} onOpenChange={titleTooltip.handleTooltipOpenChange}>
              <TooltipTrigger asChild>
                {clickable && localRunTarget ? (
                  <button
                    type="button"
                    className="block w-full cursor-pointer text-left"
                    onClick={() =>
                      onSelectRun(localRunTarget.projectId!, localRunTarget.localTaskId!, localRunTarget.runId!)
                    }
                    {...triggerEvents}
                  >
                    {content}
                  </button>
                ) : (
                  <div className="block w-full text-left" {...triggerEvents}>
                    {content}
                  </div>
                )}
              </TooltipTrigger>
              <TooltipContent
                side="top"
                sideOffset={6}
                className="max-w-[360px] whitespace-pre-wrap break-words text-xs"
              >
                {card.title}
              </TooltipContent>
            </Tooltip>
          </div>
          <div className="flex shrink-0 items-center gap-0.5">
            {executable && (
              <Button
                size="icon"
                variant="ghost"
                className="size-7"
                disabled={executionStale || busy}
                onClick={() => onPrepare(executable)}
                aria-label={t('conversation.sidebar.remoteTasks.executeTask')}
              >
                {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Play className="size-3.5" />}
              </Button>
            )}
            {canRerun && (
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button
                    size="icon"
                    variant="ghost"
                    className="size-7"
                    disabled={issueStale || executionStale || readOnly || busy}
                    onClick={() => onRerun(card.issueId)}
                    aria-label={dispatchLabel}
                  >
                    {busy ? <Loader2 className="size-3.5 animate-spin" /> : dispatchTodo ? <Play className="size-3.5" /> : <RotateCcw className="size-3.5" />}
                  </Button>
                </TooltipTrigger>
                <TooltipContent side="top" className="text-xs">{dispatchLabel}</TooltipContent>
              </Tooltip>
            )}
            {!executable && !canRerun && busy && (
              <Loader2 className="size-3.5 animate-spin text-muted-foreground" />
            )}
          </div>
        </div>
        {showNodeDeliveryHint && <NodeDeliveryHint t={t} />}
      </CardContent>
    </Card>
  );
}

function DirectTaskCard({
  task,
  busy,
  stale,
  onPrepare,
  onRemove,
  onSelectRun,
  t,
}: {
  task: RemoteTaskVm;
  busy: boolean;
  stale: boolean;
  onPrepare: (task: RemoteTaskVm) => void;
  onRemove: (task: RemoteTaskVm) => void;
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
  t: TranslationFn;
}) {
  const readOnly = useReadOnlyExperience();
  const executable = canPrepareRemoteTask(task);
  const ready = executable && isTaskReady(task);
  const issueKind = visibleIssueKind(task.kind);
  const terminal = task.status === 'completed' || task.status === 'failed';
  const readyHint = t('remote.taskManagement.readiness.readyHint');
  const dpmsHint = t('remote.taskManagement.dpms.hint');
  const statusTone = REMOTE_STATUS_TONE[task.status] ?? REMOTE_STATUS_TONE.queued;

  const { projectId, localTaskId, runId } = task;
  const clickable = !!(projectId?.trim() && localTaskId?.trim() && runId?.trim());

  const titleTooltip = useTitleOverflowTooltip();
  const triggerEvents = titleTooltipTriggerEvents(titleTooltip);

  const content = (
    <div className="space-y-1.5">
      <div
        ref={titleTooltip.valueRef}
        data-remote-task-title="true"
        className="truncate text-[13px] font-medium leading-snug text-foreground"
      >
        {task.title}
      </div>
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        {issueKind && (
          <Badge
            variant="outline"
            className={cn('h-4 shrink-0 px-1 text-[10px] leading-none', REMOTE_ISSUE_KIND_TONE[issueKind])}
          >
            {t(`remote.taskManagement.issueKind.${issueKind}`)}
          </Badge>
        )}
        <Badge variant="outline" className={cn('h-4 shrink-0 px-1 text-[10px] leading-none', statusTone)}>
          {t(`conversation.sidebar.remoteTasks.status.${task.status}`, task.status)}
        </Badge>
        {task.dpmsLinkPending && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Badge
                variant="outline"
                className={cn(
                  'h-4 shrink-0 px-1 text-[10px] leading-none',
                  'border-transparent bg-destructive/15 text-destructive',
                )}
              >
                {t('remote.taskManagement.dpms.badge')}
              </Badge>
            </TooltipTrigger>
            <TooltipContent side="top" className="text-xs">{dpmsHint}</TooltipContent>
          </Tooltip>
        )}
        {ready && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Badge
                variant="outline"
                className={cn(
                  'h-4 shrink-0 px-1 text-[10px] leading-none',
                  'border-transparent bg-emerald-500/15 text-emerald-600 dark:text-emerald-300',
                )}
              >
                {t('remote.taskManagement.readiness.ready')}
              </Badge>
            </TooltipTrigger>
            <TooltipContent side="top" className="text-xs">{readyHint}</TooltipContent>
          </Tooltip>
        )}
        {task.lastActivityAt && <CardTimeText value={task.lastActivityAt} testId="direct-task-time" />}
      </div>
    </div>
  );

  return (
    <Card className={cn('gap-2 py-2.5 shadow-none', busy && 'pointer-events-none opacity-60')}>
      <CardContent className="@container px-3">
        <div className="flex items-center gap-1.5">
          <div className="min-w-0 flex-1">
            <Tooltip open={titleTooltip.tooltipOpen} onOpenChange={titleTooltip.handleTooltipOpenChange}>
              <TooltipTrigger asChild>
                {clickable && projectId && localTaskId && runId ? (
                  <button
                    type="button"
                    className="block w-full cursor-pointer text-left"
                    onClick={() => onSelectRun(projectId, localTaskId, runId)}
                    {...triggerEvents}
                  >
                    {content}
                  </button>
                ) : (
                  <div className="block w-full text-left" {...triggerEvents}>
                    {content}
                  </div>
                )}
              </TooltipTrigger>
              <TooltipContent
                side="top"
                sideOffset={6}
                className="max-w-[360px] whitespace-pre-wrap break-words text-xs"
              >
                {task.title}
              </TooltipContent>
            </Tooltip>
          </div>
          <div className="flex shrink-0 items-center gap-0.5">
            {executable && (
              <Button
                size="icon"
                variant="ghost"
                className="size-7"
                disabled={stale || busy}
                onClick={() => onPrepare(task)}
                aria-label={t('conversation.sidebar.remoteTasks.executeTask')}
              >
                {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Play className="size-3.5" />}
              </Button>
            )}
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  size="icon"
                  variant="ghost"
                  className="size-7 hover:text-destructive"
                  disabled={stale || readOnly || busy || (terminal && !clickable)}
                  onClick={() => onRemove(task)}
                  aria-label={t('conversation.sidebar.remoteTasks.removeTask')}
                >
                  {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Trash2 className="size-3.5" />}
                </Button>
              </TooltipTrigger>
              <TooltipContent side="top" className="text-xs">{t(terminal ? 'conversation.sidebar.remoteTasks.removeTaskTerminalHint' : 'conversation.sidebar.remoteTasks.removeTaskHint')}</TooltipContent>
            </Tooltip>
            {task.status !== 'queued' && busy && (
              <Loader2 className="size-3.5 animate-spin text-muted-foreground" />
            )}
          </div>
        </div>
        {isUnavailableQueuedNode(task) && <NodeDeliveryHint t={t} />}
      </CardContent>
    </Card>
  );
}
