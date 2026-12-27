// Synthetic remote-task dataset for the large-scale performance baseline.
// Pure: no DOM, no timers. The demo hands it to the production board through
// the RuntimeApi wrapper in perfProbe.tsx, so paging follows the daemon contract.
import type {
  DesktopLanguage, LocalPendingCategory, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery, LocalPendingStep,
  RemoteBoardFilter, RemoteBoardTaskVm, RemoteExecutionSummaryVm, RemoteQueueLocator, RemoteQueuePreviewVm,
  RemoteTaskBoardPageVm, RemoteTaskBoardQuery, RemoteTaskGroupVm, RemoteTaskOptionsPageVm, RemoteTaskOptionsQuery, RemoteTaskVm,
} from '@/types';
import { missing } from './history-query';
import { boardScope, boardStatuses, checkScope, optionsScope, workspace } from './management';

// Mirrors src-tauri/src/multica/task/board.rs and the local pending page size.
export const PERF_PAGE_SIZE = { groups: 20, tasks: 20, options: 50, projects: 500, pending: 50 } as const;
export const PERF_SCALE = {
  bigIssueTasks: 60, mediumIssues: 30, mediumIssueTasks: 25, projects: 60, bigProjectPlans: 60,
  // The real summary projects in-flight runs only and the history is bounded
  // to 50 records, so the first screen never carries the local run history.
  summaryRows: 12, historyRows: 50,
  // The demo never holds an unsubmitted draft, so that list stays empty.
  pending: { draft: 0, verify: 120, revise: 80 } as Record<LocalPendingCategory, number>,
} as const;

export interface PerfConfig { tasks: number; latencyMs: number; coldMs: number }

/** `#remote-tasks?perf=5000&latency=30&cold=200`. Without a positive `perf` the default demo stays untouched. */
export function perfConfigFromHash(hash: string): PerfConfig | null {
  const params = new URLSearchParams(hash.split('?')[1] ?? '');
  const raw = params.get('perf')?.trim();
  const tasks = Number(raw);
  if (!raw || !Number.isSafeInteger(tasks) || tasks < 1) return null;
  const millis = (value: string | null) => {
    const parsed = Number(value);
    return value?.trim() && Number.isFinite(parsed) && parsed >= 0 ? Math.min(Math.round(parsed), 60_000) : 0;
  };
  return { tasks, latencyMs: millis(params.get('latency')), coldMs: millis(params.get('cold')) };
}

// Remote task reads and writes the board pages can issue, plus the settings
// read that precedes every manual refresh.
export const PERF_METHODS = [
  'getMulticaSettings', 'getRemoteTaskBoard', 'getRemoteTaskOptions', 'previewRemoteQueuedTask', 'startRemoteQueuedTask',
  'listLocalPendingSubmissions', 'recordLocalManualCheck', 'reviewLocalDelivery', 'saveLocalDelivery',
  'confirmLocalDeliveryDefects', 'revokeLocalDeliveryDefects', 'submitLocalDelivery', 'getRemoteExecutionSummary',
  'getRemoteExecutionHistory', 'removeRemoteCompletedTask',
] as const satisfies readonly (keyof import('@/api/client').RuntimeApi)[];
export type PerfMethod = typeof PERF_METHODS[number];

const TASK_STATUSES = ['queued', 'dispatched', 'running', 'waiting_local_directory', 'deferred', 'completed', 'failed', 'cancelled'];
const STATUS_CYCLE = [...TASK_STATUSES, 'queued', 'running', 'completed', 'completed'];
const ISSUE_STATES = ['backlog', 'todo', 'in_progress', 'in_review', 'blocked', 'done', 'cancelled'];
const PENDING_CATEGORIES: readonly LocalPendingCategory[] = ['draft', 'verify', 'revise'];
/** verify holds the unknown outcomes, revise the failed ones; both stop inside their first upload. */
const PENDING_STATES: Record<Exclude<LocalPendingCategory, 'draft'>, ['unknown' | 'failed', LocalPendingStep, string]> = {
  verify: ['unknown', 'upload', 'delivery.upload_unknown'], revise: ['failed', 'upload', 'delivery.upload_rejected'],
};
const STAMP = '2026-09-09T01:00:00Z';
const CURSOR_PREFIX = 'perf-c1:';
const LOCAL_PROJECT_ID = 'default';

interface PerfIssue {
  n: number; issueId: string; key: string; status: string; projectId: string; planId: string | null; planKnown: boolean;
  taskStart: number; taskCount: number; big: boolean;
}
interface PerfProject { id: string; planIds: string[] }
// k: group page | tasks of one issue | release plans | local pending. f/p/n/v/s/i/x bind the query.
interface Cursor {
  k: 'g' | 't' | 'p' | 'l'; r: string; o: number; f?: RemoteBoardFilter; p?: string | null; n?: 0 | 1 | 2; v?: string;
  s?: string; i?: string; x?: string; c?: LocalPendingCategory;
}

const invalidCursor = (): never => { throw { code: 'demo.invalid-cursor', params: {} }; };
const invalidQuery = (): never => { throw { code: 'demo.invalid-query', params: {} }; };

function encodeCursor(cursor: Cursor) { return CURSOR_PREFIX + JSON.stringify(cursor); }

function decodeCursor(cursor: string): Cursor {
  let value: Partial<Cursor> | null = null;
  try { value = cursor.startsWith(CURSOR_PREFIX) ? JSON.parse(cursor.slice(CURSOR_PREFIX.length)) : null; } catch { value = null; }
  if (!value || typeof value !== 'object' || !['g', 't', 'p', 'l'].includes(value.k ?? '')
    || typeof value.r !== 'string' || !Number.isSafeInteger(value.o) || (value.o as number) < 0) invalidCursor();
  return value as Cursor;
}

function sameBoardScope(a: Partial<Cursor>, b: Partial<Cursor>) {
  return a.f === b.f && a.p === b.p && a.n === b.n && a.v === b.v && a.s === b.s;
}

// Deterministic bilingual vocabulary. Every row is a pure function of its index.
const ZH = {
  projects: ['订单中心', '支付网关', '结算对账', '库存同步', '消息通知', '权限中心', '审计日志', '数据看板', '搜索服务', '会员积分',
    '风控规则', '配置中心', '任务调度', '文件存储', '告警通道', '移动端站点', '开放平台', '客服工单', '营销活动', '账单导出'],
  scopes: ['', '（国际站）', '（小程序）'],
  actions: ['重构', '优化', '补齐', '迁移', '统一', '加固', '梳理', '联调', '回归验证'],
  objects: ['异常分支', '边界条件', '幂等处理', '错误码语义', '超时与重试策略', '分页游标', '并发冲突处理', '降级路径', '埋点与监控', '历史数据兼容'],
  tails: ['覆盖跨时区与月末结算场景', '补充回归用例与灰度开关', '兼容历史数据与旧版客户端', '确保失败可重试且不重复扣减', '补齐监控告警与操作审计',
    '降低首屏加载与接口耗时', '按门店与渠道分别验证', '在发布前完成联调与回归', '统一错误码并对前端透明', '避免高峰时段的重复提交'],
  plans: ['九月发布', '十月发布', '十一月发布', '季度稳定版', '试点发布', '热修复', '年度大版本', '灰度发布'],
  agents: ['后端工程师', '前端工程师', '测试工程师', '产品设计师', '数据分析师', '运维工程师', '架构师', '技术文档工程师'],
  nodes: ['补充回归用例', '梳理接口约定', '编写技术方案', '验证边界条件', '更新设计稿', '核对数据口径', '补充监控埋点', '执行联调', '整理发布说明', '复核安全基线'],
  goal: '按需求完成本轮任务并产出可验证的结果', materials: ['需求说明', '接口约定文档'], requirements: ['补充回归用例', '更新接口文档'],
  feedback: '上一轮评审要求补充边界条件',
};
type Bank = typeof ZH;
const EN: Bank = {
  projects: ['Order center', 'Payment gateway', 'Settlement reconciliation', 'Inventory sync', 'Notifications', 'Access center', 'Audit logs',
    'Dashboards', 'Search service', 'Loyalty points', 'Risk rules', 'Config center', 'Task scheduling', 'File storage', 'Alert channels',
    'Mobile site', 'Open platform', 'Support tickets', 'Campaigns', 'Billing export'],
  scopes: ['', ' (Global)', ' (Mini app)'],
  actions: ['Rework', 'Tune', 'Complete', 'Migrate', 'Unify', 'Harden', 'Clarify', 'Integrate', 'Re-verify'],
  objects: ['error branches', 'edge cases', 'idempotent handling', 'error code semantics', 'timeout and retry policy', 'paging cursors',
    'concurrent conflict handling', 'degradation paths', 'metrics and monitoring', 'legacy data compatibility'],
  tails: ['across time zones and month-end settlement', 'with regression cases and a rollout switch', 'with legacy data and older clients',
    'so failed calls retry without double charging', 'with alerts and an audit trail', 'and cut first-screen and API latency',
    'per store and channel', 'before the release', 'and keep error codes transparent to the UI', 'during peak hours'],
  plans: ['September release', 'October release', 'November release', 'Quarterly stable', 'Pilot release', 'Hotfix', 'Annual major', 'Canary release'],
  agents: ['Backend engineer', 'Frontend engineer', 'QA engineer', 'Product designer', 'Data analyst', 'SRE', 'Architect', 'Technical writer'],
  nodes: ['Add regression cases', 'Clarify the API contract', 'Write the technical design', 'Verify edge cases', 'Update the mockups', 'Reconcile metrics',
    'Add monitoring events', 'Run integration tests', 'Draft release notes', 'Review the security baseline'],
  goal: 'Finish this round of the requirement with a verifiable result', materials: ['Requirement notes', 'API contract'],
  requirements: ['Add regression cases', 'Update the API documentation'],
  feedback: 'The previous review asked for missing edge cases',
};

export interface PerfDataset {
  readonly stats: {
    tasks: number; issues: number; projects: number; bigIssueId: string | null; bigProjectId: string;
    summaryRows: number; historyRows: number; pending: Record<LocalPendingCategory, number>;
  };
  board(query: RemoteTaskBoardQuery): RemoteTaskBoardPageVm;
  options(query: RemoteTaskOptionsQuery): RemoteTaskOptionsPageVm;
  pending(query: LocalPendingQuery): LocalPendingPageVm;
  executionSummary(workspaceId: string): RemoteExecutionSummaryVm;
  executionHistory(workspaceId: string): RemoteExecutionSummaryVm;
  /** null: the id is not a synthetic queued task, so the caller keeps the demo behaviour. */
  preview(locator: RemoteQueueLocator): RemoteQueuePreviewVm | null;
  /** Changes one task's status for later reads; null restores the synthetic value. */
  setTaskStatus(remoteTaskId: string, status: string | null): void;
  projectName(projectId: string): string | null;
}

const planCount = (projectNo: number) => (projectNo === 1 ? PERF_SCALE.bigProjectPlans : projectNo % 4 === 2 ? 3 : projectNo % 3 === 0 ? 1 : 0);

export function createPerfDataset(tasks: number, language: () => DesktopLanguage): PerfDataset {
  // Built on the first remote read, never at module load.
  let cache: { issues: PerfIssue[]; projects: PerfProject[] } | null = null;
  function model() {
    if (cache) return cache;
    const big = Math.min(PERF_SCALE.bigIssueTasks, tasks);
    const mediumTasks = Math.min(PERF_SCALE.mediumIssues * PERF_SCALE.mediumIssueTasks, Math.max(0, tasks - big));
    const mediumIssues = Math.ceil(mediumTasks / PERF_SCALE.mediumIssueTasks);
    const rest = tasks - big - mediumTasks;
    const smallIssues = Math.ceil(rest / PERF_PAGE_SIZE.tasks);
    const base = smallIssues ? Math.floor(rest / smallIssues) : 0;
    const extra = smallIssues ? rest % smallIssues : 0;
    const issues: PerfIssue[] = [];
    let start = 0;
    const push = (taskCount: number, kind: 'small' | 'big' | 'medium') => {
      const n = issues.length + 1;
      const projectNo = ((n - 1) % PERF_SCALE.projects) + 1;
      const plans = planCount(projectNo);
      issues.push({
        n, issueId: `perf-issue-${n}`, key: `GB-${1000 + n}`, status: ISSUE_STATES[(n + 2) % ISSUE_STATES.length],
        projectId: `perf-project-${projectNo}`,
        // Issues without plans, and every fifth issue, are unscheduled.
        planId: plans === 0 || n % 5 === 0 ? null : String(71992547400000 + projectNo * 100 + (n % plans)),
        planKnown: projectNo % 7 !== 0, taskStart: start, taskCount, big: kind === 'big',
      });
      start += taskCount;
    };
    // The first group page holds ordinary issues; the big one opens page two.
    const leading = Math.min(smallIssues, PERF_PAGE_SIZE.groups);
    for (let n = 0; n < leading; n++) push(base + (n < extra ? 1 : 0), 'small');
    if (big) push(big, 'big');
    for (let n = 0; n < mediumIssues; n++) push(Math.min(PERF_SCALE.mediumIssueTasks, mediumTasks - n * PERF_SCALE.mediumIssueTasks), 'medium');
    for (let n = leading; n < smallIssues; n++) push(base + (n < extra ? 1 : 0), 'small');
    const projects = Array.from({ length: PERF_SCALE.projects }, (_, index) => ({
      id: `perf-project-${index + 1}`,
      planIds: Array.from({ length: planCount(index + 1) }, (_, plan) => String(71992547400000 + (index + 1) * 100 + plan)),
    }));
    cache = { issues, projects };
    return cache;
  }

  const en = () => language() === 'en';
  const bank = () => (en() ? EN : ZH);
  function projectName(projectId: string): string | null {
    const match = /^perf-project-(\d+)$/.exec(projectId);
    const no = match ? Number(match[1]) : 0;
    if (!match || no < 1 || no > model().projects.length) return null;
    const text = bank();
    return `${text.projects[(no - 1) % text.projects.length]}${text.scopes[Math.floor((no - 1) / text.projects.length)]}`;
  }
  function planName(issue: PerfIssue): string | null {
    if (issue.planId === null) return null;
    const text = bank();
    const index = model().projects[Number(issue.projectId.slice('perf-project-'.length)) - 1].planIds.indexOf(issue.planId);
    return `${text.plans[index % text.plans.length]} ${2026 - Math.floor(index / text.plans.length)}`;
  }
  function title(n: number) {
    const text = bank();
    const area = text.projects[(n * 13 + 5) % text.projects.length];
    const action = text.actions[(n * 7) % text.actions.length];
    const object = text.objects[(n * 11 + 3) % text.objects.length];
    const tail = text.tails[(n * 17 + 1) % text.tails.length];
    return en() ? `${action} ${object} for the ${area.toLowerCase()}, ${tail}` : `${area}${action}${object}，${tail}`;
  }
  const statusOf = (issue: PerfIssue, j: number) => (issue.big ? 'queued' : STATUS_CYCLE[(issue.n * 5 + j * 7) % STATUS_CYCLE.length]);
  const statusOverrides = new Map<string, string>();
  function task(issue: PerfIssue, j: number): RemoteBoardTaskVm {
    const g = issue.taskStart + j;
    const text = bank();
    const remoteTaskId = `perf-task-${g + 1}`;
    return {
      remoteTaskId, nodeName: text.nodes[(g * 5) % text.nodes.length], round: (g % 4) + 1,
      agentName: text.agents[(g * 3 + j) % text.agents.length], status: statusOverrides.get(remoteTaskId) ?? statusOf(issue, j),
    };
  }
  function group(issue: PerfIssue, tasks: RemoteBoardTaskVm[], nextCursor: string | null): RemoteTaskGroupVm {
    return {
      issueId: issue.issueId, issueKey: issue.key, issueTitle: title(issue.n), issueStatus: issue.status,
      projectName: projectName(issue.projectId),
      // An omitted plan name means plan information is unavailable; null means unscheduled.
      ...(issue.planKnown && { planName: planName(issue) }),
      tasks, nextCursor,
    };
  }

  function board(query: RemoteTaskBoardQuery): RemoteTaskBoardPageVm {
    checkScope(query);
    const { filter, projectId, planId, search, cursor, issueId } = query;
    if ((projectId === null && planId !== undefined) || (issueId !== null && cursor === null)) invalidQuery();
    const term = search.trim().toLowerCase();
    const bound = {
      f: filter, p: projectId, n: planId === undefined ? (0 as const) : planId === null ? (1 as const) : (2 as const),
      v: typeof planId === 'string' ? planId : undefined, s: term,
    };
    const statuses = filter === 'all' ? undefined : boardStatuses[filter];
    const matches: { issue: PerfIssue; tasks: number[] }[] = [];
    for (const issue of model().issues) {
      if (projectId !== null && issue.projectId !== projectId) continue;
      // Like the daemon: an issue whose plan is unknown matches no plan filter.
      if (planId !== undefined && (!issue.planKnown || issue.planId !== planId)) continue;
      if (term && !issue.key.toLowerCase().includes(term) && !title(issue.n).toLowerCase().includes(term)) continue;
      const tasks: number[] = [];
      for (let j = 0; j < issue.taskCount; j++) if (!statuses || statuses.includes(statusOf(issue, j))) tasks.push(j);
      if (tasks.length) matches.push({ issue, tasks });
    }
    const scope = { r: boardScope.registrationId, ...bound };
    let offset = 0;
    if (cursor !== null) {
      const parsed = decodeCursor(cursor);
      const pageSize = issueId === null ? PERF_PAGE_SIZE.groups : PERF_PAGE_SIZE.tasks;
      if (parsed.r !== boardScope.registrationId || !sameBoardScope(parsed, bound) || parsed.o % pageSize !== 0
        || (issueId === null ? parsed.k !== 'g' : parsed.k !== 't' || parsed.i !== issueId)) invalidCursor();
      offset = parsed.o;
    }
    if (issueId !== null) {
      // Deep read of one issue: a single group, continued only inside that issue.
      const match = matches.find(row => row.issue.issueId === issueId);
      if (!match || offset >= match.tasks.length) return missing();
      const rows = match.tasks.slice(offset, offset + PERF_PAGE_SIZE.tasks).map(j => task(match.issue, j));
      const next = offset + rows.length;
      return {
        ...boardScope, execution: 'gateway',
        groups: [group(match.issue, rows, next < match.tasks.length ? encodeCursor({ k: 't', i: issueId, o: next, ...scope }) : null)],
        nextCursor: null,
      };
    }
    if (cursor !== null && offset >= matches.length) invalidCursor();
    const groups = matches.slice(offset, offset + PERF_PAGE_SIZE.groups).map(({ issue, tasks }) => group(issue,
      tasks.slice(0, PERF_PAGE_SIZE.tasks).map(j => task(issue, j)),
      tasks.length > PERF_PAGE_SIZE.tasks ? encodeCursor({ k: 't', i: issue.issueId, o: PERF_PAGE_SIZE.tasks, ...scope }) : null));
    const next = offset + groups.length;
    return { ...boardScope, groups, execution: 'gateway', nextCursor: next < matches.length ? encodeCursor({ k: 'g', o: next, ...scope }) : null };
  }

  function options(query: RemoteTaskOptionsQuery): RemoteTaskOptionsPageVm {
    checkScope(query);
    const { projectId, cursor } = query;
    const projects = model().projects;
    // The daemon returns the workspace project list unpaginated.
    if (projectId === null) {
      if (cursor !== null) invalidCursor();
      return { ...optionsScope, projectId, items: projects.map(row => ({ id: row.id, name: projectName(row.id) ?? row.id })), nextCursor: null };
    }
    const project = projects.find(row => row.id === projectId) ?? missing();
    let offset = 0;
    if (cursor !== null) {
      const parsed = decodeCursor(cursor);
      if (parsed.k !== 'p' || parsed.r !== boardScope.registrationId || parsed.x !== projectId
        || parsed.o % PERF_PAGE_SIZE.options !== 0 || parsed.o >= project.planIds.length) invalidCursor();
      offset = parsed.o;
    }
    const text = bank();
    const items = project.planIds.slice(offset, offset + PERF_PAGE_SIZE.options).map((id, index) => {
      const at = offset + index;
      return { id, name: `${text.plans[at % text.plans.length]} ${2026 - Math.floor(at / text.plans.length)}` };
    });
    const next = offset + items.length;
    return {
      ...optionsScope, projectId, items,
      nextCursor: next < project.planIds.length ? encodeCursor({ k: 'p', x: projectId, o: next, r: boardScope.registrationId }) : null,
    };
  }

  // Every third row points at a task on the first board page.
  function pendingRows(category: LocalPendingCategory): LocalPendingItemVm[] {
    if (category === 'draft') return [];
    const [state, step, code] = PENDING_STATES[category];
    return Array.from({ length: PERF_SCALE.pending[category] }, (_, index): LocalPendingItemVm => {
      const remoteTaskId = index % 3 === 0 ? `perf-task-${Math.floor(index / 3) + (category === 'verify' ? 1 : 51)}` : `perf-pending-${category}-${index}`;
      if (index % 25 === 24) return { kind: 'corrupt', remoteTaskId, updatedAt: 1757379600 - index * 60 };
      return {
        kind: 'submission', remoteTaskId,
        updatedAt: 1757379600 - index * 60, revision: (index % 4) + 1, state, step,
        // Only a rejected result with nothing written remotely is taken again.
        resubmittable: state === 'failed',
        ...(step === 'upload' ? { field: 'report' } : step === 'create_defect' ? { ordinal: index % 3 } : {}),
        detail: { code, ...(step === 'upload' ? { field: 'report' } : step === 'create_defect' ? { ordinal: index % 3 } : {}) },
      };
    });
  }

  function pending(query: LocalPendingQuery): LocalPendingPageVm {
    if (query.workspaceId !== workspace.id || query.bindingGeneration !== optionsScope.bindingGeneration) missing();
    if (!PENDING_CATEGORIES.includes(query.category)) invalidQuery();
    if (query.registrationId !== undefined && query.registrationId !== boardScope.registrationId) missing();
    const rows = pendingRows(query.category);
    let offset = 0;
    if (query.cursor !== null) {
      const parsed = decodeCursor(query.cursor);
      if (parsed.k !== 'l' || parsed.c !== query.category || parsed.r !== boardScope.registrationId
        || parsed.o % PERF_PAGE_SIZE.pending !== 0 || parsed.o >= rows.length) invalidCursor();
      offset = parsed.o;
    }
    const items = rows.slice(offset, offset + PERF_PAGE_SIZE.pending);
    const next = offset + items.length;
    return {
      workspaceId: query.workspaceId, bindingGeneration: query.bindingGeneration, runtimeId: boardScope.runtimeId,
      registrationId: boardScope.registrationId, category: query.category, items,
      nextCursor: next < rows.length ? encodeCursor({ k: 'l', c: query.category, o: next, r: boardScope.registrationId }) : null,
    };
  }

  function executionRow(id: string, index: number): RemoteTaskVm {
    const hit = /^perf-task-(\d+)$/.exec(id);
    const issue = hit ? model().issues.find(row => Number(hit[1]) - 1 >= row.taskStart && Number(hit[1]) - 1 < row.taskStart + row.taskCount) : undefined;
    return {
      id, issueRef: issue?.issueId ?? null, status: issue ? statusOf(issue, Number(hit![1]) - 1 - issue.taskStart) : 'completed',
      workspaceId: workspace.id, title: title(issue?.n ?? index + 5000), lastActivityAt: STAMP, kind: null,
      localTaskId: `perf-local-task-${index + 1}`, runId: `perf-run-${index + 1}`, projectId: LOCAL_PROJECT_ID,
    };
  }
  // One tenth of the rows point at tasks of the first board page.
  function execution(workspaceId: string, history: boolean): RemoteExecutionSummaryVm {
    if (workspaceId !== workspace.id) return { bindingGeneration: optionsScope.bindingGeneration, workspaceId, syncComplete: false, tasks: [] };
    const rows = history ? PERF_SCALE.historyRows : PERF_SCALE.summaryRows;
    return {
      bindingGeneration: optionsScope.bindingGeneration, workspaceId, syncComplete: true,
      tasks: Array.from({ length: rows }, (_, index) => executionRow(
        index < rows / 10 ? `perf-task-${index + 201}` : `perf-${history ? 'history' : 'live'}-${index}`, index)),
    };
  }

  function preview(locator: RemoteQueueLocator): RemoteQueuePreviewVm | null {
    checkScope(locator);
    const hit = /^perf-task-(\d+)$/.exec(locator.remoteTaskId);
    const global = hit ? Number(hit[1]) - 1 : -1;
    const issue = hit ? model().issues.find(row => global >= row.taskStart && global < row.taskStart + row.taskCount) : undefined;
    if (!issue || statusOf(issue, global - issue.taskStart) !== 'queued') return null;
    const row = task(issue, global - issue.taskStart);
    const text = bank();
    const goal = en() ? `${row.nodeName} for "${title(issue.n)}".` : `完成“${title(issue.n)}”中的${row.nodeName}。`;
    return {
      ...boardScope, remoteTaskId: row.remoteTaskId, goal, materials: [...text.materials],
      outputFields: text.requirements.map((name, index) => ({ key: `field-${index + 1}`, name, kind: 'text' as const, required: true })),
      handoff: issue.n % 3 === 0 ? text.feedback : null,
      content: [row.nodeName, text.goal, text.requirements.join(en() ? '; ' : '；'), text.feedback].join('\n\n'), execution: 'gateway',
    };
  }

  return {
    get stats() {
      const big = model().issues.find(issue => issue.big);
      return {
        tasks, issues: model().issues.length, projects: model().projects.length, bigIssueId: big?.issueId ?? null,
        bigProjectId: model().projects.find(row => row.planIds.length === PERF_SCALE.bigProjectPlans)?.id ?? '',
        summaryRows: PERF_SCALE.summaryRows, historyRows: PERF_SCALE.historyRows, pending: { ...PERF_SCALE.pending },
      };
    },
    board, options, pending, preview, projectName,
    executionSummary: workspaceId => execution(workspaceId, false),
    executionHistory: workspaceId => execution(workspaceId, true),
    setTaskStatus: (remoteTaskId, status) => {
      if (status === null) statusOverrides.delete(remoteTaskId); else statusOverrides.set(remoteTaskId, status);
    },
  };
}

export function responseBytes(response: unknown) {
  const json = JSON.stringify(response);
  return json === undefined ? 0 : new TextEncoder().encode(json).length;
}

/** Method + normalized arguments: the identity of one server read. */
export function canonicalJson(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(',')}]`;
  if (value && typeof value === 'object') {
    return `{${Object.keys(value as Record<string, unknown>).sort()
      .map(key => `${JSON.stringify(key)}:${canonicalJson((value as Record<string, unknown>)[key])}`).join(',')}}`;
  }
  return JSON.stringify(value) ?? 'null';
}
