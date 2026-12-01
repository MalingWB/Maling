import { useState } from 'react';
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
import type { RemoteIssueVm, RemoteTaskVm } from '../../types';

/**
 * 远程任务看板（presentational，issue 锚）：一张卡 = 一个 Multica issue，列 = 6 类
 * issue category（闭集）；task 降为卡内执行徽标。
 *
 * 数据/订阅/动作（connect/prepare/rerun/remove/刷新/workspace 选择）由容器页
 * `RemoteTaskManagementPage` 持有；本组件只接收「选定工作空间的 issue 卡 + 直接任务」，
 * 按 category 分桶到 6 列，逐卡渲染。
 *
 * 码灵对 issue 状态**零写入**：不提供任何改 issue 状态的入口（无右键、无拖卡、无状态
 * 菜单）——看板只由执行、重试、拉取三条路径更新（设计 §2.1）。
 *
 * 卡片动作：
 * - 执行(prepare)：卡内首个 queued task 且 issue category = todo——只读取需求正文 + 绑定
 *   composer，任务仍 queued，发送时才 claim+start；含 running task 的卡不出执行入口；issue
 *   被 multica 手工/他端挪离 todo 后同样不出（本地执行会把 issue 写回 in_progress，覆盖远端流转）
 * - 重新执行(rerun)：卡内无 queued/running 且 category ∈ 非 in_progress 闭集时，取卡内
 *   最新终态 task 重试（canRerunIssueCard 判定）
 * - 移出列表(remove)：全终态卡删除该 issue 下全部本地终态历史；含 active task 卡仅视图
 *   隐藏（刷新恢复）——容器按 canRemoveIssueCard 派发
 * - 跳转会话：卡片主体点击 → 优先卡内带本地链接的 running run（看现场），否则最新带本地
 *   链接的终态 run（回看）（pickLocalRunTarget）
 *
 * 卡片主体（key + 标题 + 徽标区）悬停显示被截断的全名：仅真实溢出时弹出（ui-interaction §9），
 * 操作按钮在命中区之外。
 */

/// 看板列定义：6 类 issue category 闭集（双 L `cancelled`），与 Multica `validIssueStatuses`
/// 一一对应。列必须严格等于这 6 类——闭集外/缺失的卡后端已丢弃（接口缺陷，不出第 7 列）。
export const BOARD_COLUMNS = ['backlog', 'todo', 'in_progress', 'blocked', 'done', 'cancelled'] as const;
export type BoardColumnCategory = (typeof BOARD_COLUMNS)[number];

/// 渲染列 = 6 类闭集去掉 `backlog`（内网初测定版）：对码灵而言 backlog（未排期）没有执行
/// 决策意义——该列不渲染，backlog 卡不展示（issue 进入 todo 起可见）。闭集本身仍是数据
/// 契约：`bucketIssuesByCategory` 照旧 6 桶，服务端 category 语义不变。
/// 导出供单测固化「渲染 5 列 + backlog 不出场」这一呈现层验收。
export const VISIBLE_BOARD_COLUMNS: readonly BoardColumnCategory[] = BOARD_COLUMNS.filter(
  (category) => category !== 'backlog',
);

/// 列内分批呈现（内网初测反馈）：每列首屏渲染张数，列底「加载更多」再放一批。纯渲染窗口
/// ——数据仍一次全量返回（每 workspace 卡数有界，见开发设计 §3），不引入后端分页。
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

/// issue category → 列头计数色调（看板词汇：待办池=灰、待办=蓝、进行中=黄、已阻塞=红、
/// 已完成=绿、已取消=灰）。结构化管理（杜绝硬编码）：每个 category 一个色调类，经 Badge
/// className（twMerge 合并）应用。导出供单测固化「6 个 category 各有色调」这一接口层验收。
export const ISSUE_CATEGORY_TONE: Record<BoardColumnCategory, string> = {
  backlog: 'border-transparent bg-muted text-muted-foreground',
  todo: 'border-transparent bg-sky-500/15 text-sky-600 dark:text-sky-300',
  in_progress: 'border-transparent bg-amber-500/15 text-amber-600 dark:text-amber-300',
  blocked: 'border-transparent bg-destructive/15 text-destructive',
  done: 'border-transparent bg-emerald-500/15 text-emerald-600 dark:text-emerald-300',
  cancelled: 'border-transparent bg-muted text-muted-foreground',
};

/// task 执行状态 → 卡内徽标色调（task 降为卡内执行徽标：queued=灰、running=黄、
/// completed=绿、failed=红）。normalize 后 status 闭集即这 4 个。
export const REMOTE_STATUS_TONE: Record<string, string> = {
  queued: 'border-transparent bg-muted text-muted-foreground',
  running: 'border-transparent bg-amber-500/15 text-amber-600 dark:text-amber-300',
  completed: 'border-transparent bg-emerald-500/15 text-emerald-600 dark:text-emerald-300',
  failed: 'border-transparent bg-destructive/15 text-destructive',
};

/// issue 卡主 task 状态徽标的可渲染闭集：仅 running/failed 渲染。列 = issue 状态
/// （multica 可直接流转），徽标 = 本地 task 执行状态——两源独立，queued/completed 的
/// 「待办」「已完成」与列头语义重复，issue 被 multica 手工挪列后还会与列位置矛盾
/// （multica 状态同步后的违和来源）；running/failed 是列位置推不出的本地执行事实，
/// 保留。direct task 卡无列上下文（状态徽标是唯一状态信号），不受此闭集约束。
export const REMOTE_CARD_STATUS_BADGES = ['running', 'failed'] as const;

/// 纯函数：issue 卡主 task 状态是否渲染徽标。导出供单测固化闭集（对齐 visibleIssueKind）。
export function visibleCardStatus(status: string): boolean {
  return (REMOTE_CARD_STATUS_BADGES as readonly string[]).includes(status);
}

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

/// 纯函数：issue 卡「主 task」= 卡内首行（后端固定排序 running → queued → 终态倒序，
/// 首行即当前真相）。导出供单测固化主 task 选取规则。
export function pickPrimaryTask(card: Pick<RemoteIssueVm, 'tasks'>): RemoteTaskVm | null {
  return card.tasks[0] ?? null;
}

/// 可「执行」的 issue category 闭集（内网初测反馈）：queued task 只在 issue 仍处 `todo`
/// 时提供执行入口。服务端生命周期（抓包确认）：task start → issue 置 in_progress、
/// complete → 置 done、rerun 受理 → done 回 todo——非 todo 卡上残留的 queued task 意味着
/// issue 已被 multica 手工/他端挪离待办，本地执行会把 issue 写回 in_progress、覆盖远端
/// 流转，故不出入口。backlog 不列入：该列不渲染（VISIBLE_BOARD_COLUMNS），无 UI 出口。
/// 导出供单测固化「执行门控闭集」（与 RERUN_ELIGIBLE_ISSUE_CATEGORIES 对称的结构化管理）。
export const EXECUTABLE_ISSUE_CATEGORIES = ['todo'] as const;

/// 纯函数：卡内首个 queued task（执行入口目标）。门控：issue category ∈
/// [`EXECUTABLE_ISSUE_CATEGORIES`]（非待办卡不出执行入口）；含 running 的卡不出——同一
/// issue 的执行串行（multica 按 issue+agent 串行派发，claim 端有 NOT EXISTS 守卫，第二
/// 任务发送时只会被拒）。导出供单测固化。
export function pickExecutableTask(card: Pick<RemoteIssueVm, 'tasks' | 'statusCategory'>): RemoteTaskVm | null {
  const category = card.statusCategory;
  if (!category || !(EXECUTABLE_ISSUE_CATEGORIES as readonly string[]).includes(category)) return null;
  if (card.tasks.some((task) => task.status === 'running')) return null;
  return card.tasks.find((task) => task.status === 'queued') ?? null;
}

/// 纯函数：卡内最新带本地链接的终态 task（回看 + rerun 目标）。终态行按 completed_at
/// 倒序传入（后端保证），带本地 run 链接者优先——本地无会话的终态行（远程他端完成）
/// 不可回看。导出供单测固化选取规则。
export function pickLatestTerminalTask(card: Pick<RemoteIssueVm, 'tasks'>): RemoteTaskVm | null {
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
export function pickLocalRunTarget(card: Pick<RemoteIssueVm, 'tasks'>): RemoteTaskVm | null {
  return (
    card.tasks.find(
      (task) => task.status === 'running' && task.projectId && task.localTaskId && task.runId,
    ) ?? pickLatestTerminalTask(card)
  );
}

/// 可「重新执行」的 issue category 闭集（rerun 门控，设计 §7.2）：无 queued/running task
/// 且 category ∈ {backlog,todo,done,blocked,cancelled} 才给入口。`in_progress` 不给——
/// 他端执行，或本地已停但远端仍 running（已知行为），重跑会在服务端撞串行派发。
export const RERUN_ELIGIBLE_ISSUE_CATEGORIES = ['backlog', 'todo', 'done', 'blocked', 'cancelled'] as const;

/// 纯函数：issue 卡当前是否可「重新执行」。条件：卡内无 queued/running task **且**
/// category ∈ [`RERUN_ELIGIBLE_ISSUE_CATEGORIES`]。未同步到 category（null，理论不会
/// 出现——后端闭集外已丢卡）→ 不可。导出供单测固化判定真值表。
export function canRerunIssueCard(
  card: Pick<RemoteIssueVm, 'tasks' | 'statusCategory'>,
): boolean {
  const hasActive = card.tasks.some((task) => task.status === 'queued' || task.status === 'running');
  if (hasActive) return false;
  const category = card.statusCategory;
  return category !== null && (RERUN_ELIGIBLE_ISSUE_CATEGORIES as readonly string[]).includes(category);
}

/// 纯函数：issue 卡是否可「移出列表」。卡内只要有任务即可移出——语义按容器分派：
/// 全终态 → 删除该 issue 下全部本地终态历史（真删除）；含 active → 仅视图隐藏。
/// 导出供单测固化（空卡不可移出，锁接口不变量）。
export function canRemoveIssueCard(card: Pick<RemoteIssueVm, 'tasks'>): boolean {
  return card.tasks.length > 0;
}

/// 纯函数：把「选定工作空间的 issue 卡列表」按 category 分桶到 6 列。
/// 闭集外 category（理论不会出现——后端已丢卡）不入任何列，作为接口层兜底；
/// 不设「未同步」列或分区（设计 §3.5-5：列必须严格等于 6 类）。
/// 导出供单测固化分桶不变量（6 列正确 + 闭集外丢弃 + 空输入）。
export function bucketIssuesByCategory(issues: RemoteIssueVm[]): Record<BoardColumnCategory, RemoteIssueVm[]> {
  const buckets: Record<BoardColumnCategory, RemoteIssueVm[]> = {
    backlog: [],
    todo: [],
    in_progress: [],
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
  return buckets;
}

interface RemoteTaskBoardProps {
  /// 选定工作空间的 issue 卡（后端已按 updated_at 倒序）。
  issues: RemoteIssueVm[];
  /// 选定工作空间的直接任务（无 issue_ref；沿用 task 卡行为：执行 / 移出 / 回看，无 rerun）。
  directTasks: RemoteTaskVm[];
  /// 当前正在执行异步动作的 key（task id 或 issue id），对应卡片禁用 + spin。
  busyKey: string | null;
  /// 同步降级提示：true = 本轮同步失败、板面为上一轮保留快照（容器维护快照合并）。
  syncDegraded: boolean;
  /// 准备执行 queued 任务（claim-at-send 的只读取）：容器负责拉需求正文 + 预填 composer + 跳会话准备页，
  /// **不领取任务**（仍 queued），发送时才 claim+start。
  onPrepare: (task: RemoteTaskVm) => void;
  /// 重新执行 issue 卡（multica 任务重试改造）：容器负责对卡内最新终态 task 调 rerun +
  /// re-fetch（新任务经 server pending 自然进板）。
  onRerun: (card: RemoteIssueVm, task: RemoteTaskVm) => void;
  /// 移出 issue 卡：全终态卡删除本地历史，含 active 卡仅视图隐藏（容器分派）。
  onRemoveCard: (card: RemoteIssueVm) => void;
  /// 移出直接任务（原语义：终态真删除 / active 视图隐藏）。
  onRemoveDirectTask: (task: RemoteTaskVm) => void;
  /// 卡片主体（或带本地链接的终态 task 行）点击 → 直达本地 conversation-run。
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
}

export function RemoteTaskBoard({
  issues,
  directTasks,
  busyKey,
  syncDegraded,
  onPrepare,
  onRerun,
  onRemoveCard,
  onRemoveDirectTask,
  onSelectRun,
}: RemoteTaskBoardProps) {
  const { t } = useTranslation();
  const buckets = bucketIssuesByCategory(issues);
  // 列内已展开的追加批数（分批呈现）：展开量只由用户「加载更多」点击推进；30s 刷新重渲染
  // 不折叠已展开的列（data-loading §6：后台刷新不打断用户展开状态）；切换 workspace 由容器
  // `key` 重挂本组件自然重置。
  const [revealExtra, setRevealExtra] = useState<Partial<Record<BoardColumnCategory, number>>>({});

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4">
      {syncDegraded && (
        /* 同步降级提示（设计 §3.5-4）：本轮同步失败，板面为上一轮成功快照——不降级、
           不淘汰、不跳列；一行轻量提示，下一 tick 自动重试。 */
        <p
          data-testid="remote-board-sync-degraded"
          className="mt-5 shrink-0 rounded-md border border-dashed border-border/60 px-3 py-1.5 text-xs text-muted-foreground xl:mt-6"
        >
          {t('remote.taskManagement.staleBoard')}
        </p>
      )}
      <div className="grid min-h-0 flex-1 grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3 2xl:grid-cols-5">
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
                        stale={syncDegraded}
                        busy={busyKey === card.issueId || card.tasks.some((task) => task.id === busyKey)}
                        onPrepare={onPrepare}
                        onRerun={onRerun}
                        onRemove={onRemoveCard}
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
      </div>
      {directTasks.length > 0 && (
        /* 直接任务区（设计 §7.2）：6 列下方独立分区，仅非空时展示——沿用 task 卡片动作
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
                stale={syncDegraded}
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

function RemoteIssueCard({
  card,
  busy,
  stale,
  onPrepare,
  onRerun,
  onRemove,
  onSelectRun,
  t,
}: {
  card: RemoteIssueVm;
  busy: boolean;
  stale: boolean;
  onPrepare: (task: RemoteTaskVm) => void;
  onRerun: (card: RemoteIssueVm, task: RemoteTaskVm) => void;
  onRemove: (card: RemoteIssueVm) => void;
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
  t: TranslationFn;
}) {
  const readOnly = useReadOnlyExperience();
  const primary = pickPrimaryTask(card);
  const executable = pickExecutableTask(card);
  const latestTerminal = pickLatestTerminalTask(card);
  // 点击跳转目标（内网初测反馈）：优先 running 带链接（看现场），否则最新终态带链接（回看）。
  const localRunTarget = pickLocalRunTarget(card);
  const canRerun = canRerunIssueCard(card) && latestTerminal !== null;
  const issueKind = visibleIssueKind(card.kind);
  const ready = executable !== null && isTaskReady(executable);
  // rerun 血缘徽标：卡内任一 queued task 由「重新执行」产生（multica 归组语义投影）。
  const rerunBadge = card.tasks.some((task) => task.status === 'queued' && !!task.rerunOfTaskId);
  const readyHint = t('remote.taskManagement.readiness.readyHint');
  const dpmsHint = t('remote.taskManagement.dpms.hint');
  const extraCount = Math.max(card.tasks.length - 1, 0);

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
      {/* 徽标行允许换行：徽标集合无上界（类型/状态/+N/DPMS/已就绪/重跑），窄列下折行
          而不是溢出卡片边界（内网初测反馈的显示问题根因之一）。 */}
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        {issueKind && (
          <Badge
            variant="outline"
            className={cn('h-4 shrink-0 px-1 text-[10px] leading-none', REMOTE_ISSUE_KIND_TONE[issueKind])}
          >
            {t(`remote.taskManagement.issueKind.${issueKind}`)}
          </Badge>
        )}
        {primary && visibleCardStatus(primary.status) && (
          /* 主 task 状态徽标（task 降为卡内执行徽标）：卡内首行 = 当前真相；仅 running/
             failed 渲染（REMOTE_CARD_STATUS_BADGES——queued/completed 与列头重复，且
             multica 直接流转 issue 后与列位置矛盾）。 */
          <Badge
            variant="outline"
            className={cn('h-4 shrink-0 px-1 text-[10px] leading-none', REMOTE_STATUS_TONE[primary.status] ?? REMOTE_STATUS_TONE.queued)}
          >
            {t(`conversation.sidebar.remoteTasks.status.${primary.status}`, primary.status)}
          </Badge>
        )}
        {extraCount > 0 && (
          /* 任务数（+N）：同 issue 多 task 聚合的规模提示。 */
          <Badge variant="outline" className="h-4 shrink-0 px-1 text-[10px] leading-none text-muted-foreground">
            +{extraCount}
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
        {rerunBadge && (
          /* 重新执行徽标：卡内 queued task 由「重新执行」产生（rerunOfTaskId 指回源任务）。
             色调取 running（重新进入执行周期的活动信号）。 */
          <Badge
            variant="outline"
            className={cn('h-4 shrink-0 px-1 text-[10px] leading-none', REMOTE_STATUS_TONE.running)}
          >
            {t('conversation.sidebar.remoteTasks.rerunBadge')}
          </Badge>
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
              /* 执行入口：卡内首个 queued task 且 issue 仍处 todo（含未就绪 test——仅提醒不
                 阻断，§12.42；非待办卡不出入口，见 EXECUTABLE_ISSUE_CATEGORIES）。 */
              <Button
                size="icon"
                variant="ghost"
                className="size-7"
                disabled={stale || busy}
                onClick={() => onPrepare(executable)}
                aria-label={t('conversation.sidebar.remoteTasks.executeTask')}
              >
                {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Play className="size-3.5" />}
              </Button>
            )}
            {canRerun && latestTerminal && (
              /* 重新执行：无 queued/running 且 category 允许（非 in_progress）时出现，目标 =
                 卡内最新终态 task。容器调 rerun 后 re-fetch（server 单一事实源，按 id 去重）。 */
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button
                    size="icon"
                    variant="ghost"
                    className="size-7"
                    disabled={stale || readOnly || busy}
                    onClick={() => onRerun(card, latestTerminal)}
                    aria-label={t('conversation.sidebar.remoteTasks.rerunTask')}
                  >
                    {busy ? <Loader2 className="size-3.5 animate-spin" /> : <RotateCcw className="size-3.5" />}
                  </Button>
                </TooltipTrigger>
                <TooltipContent side="top" className="text-xs">{t('conversation.sidebar.remoteTasks.rerunTask')}</TooltipContent>
              </Tooltip>
            )}
            {canRemoveIssueCard(card) && (
              /* 移出列表，按卡内构成分派：全终态 → 删除该 issue 下全部本地终态历史（刷新不
                 复活）；含 active → 仅视图隐藏（刷新恢复）——容器负责语义，hint 如实说明。 */
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button
                    size="icon"
                    variant="ghost"
                    className="size-7 hover:text-destructive"
                    disabled={stale || readOnly || busy}
                    onClick={() => onRemove(card)}
                    aria-label={t('conversation.sidebar.remoteTasks.removeTask')}
                  >
                    {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Trash2 className="size-3.5" />}
                  </Button>
                </TooltipTrigger>
                <TooltipContent side="top" className="text-xs">
                  {t(hasActiveTask(card) ? 'conversation.sidebar.remoteTasks.removeTaskHint' : 'conversation.sidebar.remoteTasks.removeTaskTerminalHint')}
                </TooltipContent>
              </Tooltip>
            )}
            {!executable && !canRerun && busy && (
              <Loader2 className="size-3.5 animate-spin text-muted-foreground" />
            )}
          </div>
        </div>
      </CardContent>
    </Card>
  );
}

/// 卡内是否含 active task（queued/running）——移出 hint 与容器移出语义共用。
export function hasActiveTask(card: Pick<RemoteIssueVm, 'tasks'>): boolean {
  return card.tasks.some((task) => task.status === 'queued' || task.status === 'running');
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
  const queued = task.status === 'queued';
  const ready = queued && isTaskReady(task);
  const issueKind = visibleIssueKind(task.kind);
  const terminal = task.status === 'completed' || task.status === 'failed';
  const readyHint = t('remote.taskManagement.readiness.readyHint');
  const dpmsHint = t('remote.taskManagement.dpms.hint');
  const statusTone = REMOTE_STATUS_TONE[task.status] ?? REMOTE_STATUS_TONE.queued;

  const { projectId, localTaskId, runId } = task;
  const clickable = !!(projectId && localTaskId && runId);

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
            {queued && (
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
                  disabled={stale || readOnly || busy}
                  onClick={() => onRemove(task)}
                  aria-label={t('conversation.sidebar.remoteTasks.removeTask')}
                >
                  {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Trash2 className="size-3.5" />}
                </Button>
              </TooltipTrigger>
              <TooltipContent side="top" className="text-xs">{t(terminal ? 'conversation.sidebar.remoteTasks.removeTaskTerminalHint' : 'conversation.sidebar.remoteTasks.removeTaskHint')}</TooltipContent>
            </Tooltip>
            {!queued && busy && (
              <Loader2 className="size-3.5 animate-spin text-muted-foreground" />
            )}
          </div>
        </div>
      </CardContent>
    </Card>
  );
}
