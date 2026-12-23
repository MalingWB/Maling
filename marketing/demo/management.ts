import type { RuntimeApi } from '@/api/client';
import type {
  ContinueLocalSubmissionRequest, ContinuedSubmissionVm, RecordLocalManualCheckRequest, LocalManualCheckVm, DesktopLanguage, LocalDeliveryReviewRequest, LocalDeliveryReviewVm,
  LocalDeliverySupplementReviewRequest, LocalDeliverySupplementReviewVm,
  LocalDeliveryRevisionRequest, LocalDeliveryRevisionVm,
  LocalDeliveryEditReviewRequest, LocalDeliveryEditReviewVm, LocalDeliveryEditResultVm,
  LocalDeliveryTicketRequest, LocalDeliveryTicketVm, LocalPendingCategory, LocalPendingDraftQuery, LocalPendingDraftVm, LocalPendingItemVm,
  LocalPendingOperationVm, LocalSupplementSavedVm, LocalRevisionSavedVm, RemoteBoardTaskVm, RemoteQueueLocator, RemoteQueuePreviewVm,
  RemoteSkillListItemVm, RemoteSkillPullItemResultVm, RemoteTaskBoardQuery, RemoteTaskGroupVm,
  RemoteTaskOptionsQuery, RemoteTaskVm,
  SaveLocalDeliveryEditRequest,
  SaveLocalDeliveryRevisionRequest,
  SaveLocalDeliverySupplementRequest,
  ScheduledOccurrenceVm, ScheduledTaskVm, SubmitLocalDeliveryRequest, SubmitLocalDeliveryVm,
} from '@/types';
import { DEMO_PROJECT_ID, DEMO_RUN_ID, demoTitle } from './fixtures';
import { missing } from './history-query';

const reviewTaskId = 'demo-review';
export const workspace = { id: 'demo-team', name: 'MALING', slug: 'maling', provider: 'claude-acp' };
export const bindingGeneration = 0;
export const optionsScope = { workspaceId: workspace.id, bindingGeneration, registrationId: 'demo-registration' };
export const boardScope = { ...optionsScope, runtimeId: 'demo-runtime' };
const statementId = 'demo-statement';
const structureReviewId = 'demo-structure-review';
// 演示时间固定；所有终态都在此参考时间前 30 天内。
const timestamp = '2026-09-09T01:00:00Z';
const demoPageSize = 2;

type DemoIssue = Omit<RemoteTaskGroupVm, 'tasks' | 'nextCursor'> & { projectId: string; planId?: string | null };
type DemoTask = {
  issue: DemoIssue;
  item: RemoteBoardTaskVm;
  preview?: () => Omit<RemoteQueuePreviewVm, keyof RemoteQueueLocator | 'canExecute'>;
};

export function checkScope(scope: RemoteTaskBoardQuery | RemoteTaskOptionsQuery | RemoteQueueLocator) {
  if (scope.workspaceId !== workspace.id || scope.bindingGeneration !== bindingGeneration) missing();
  if ('remoteTaskId' in scope) {
    if (scope.runtimeId !== boardScope.runtimeId || scope.registrationId !== boardScope.registrationId) missing();
    return;
  }
  const continuing = scope.cursor !== null || ('issueId' in scope && scope.issueId !== null);
  if ((continuing || scope.registrationId !== undefined) && scope.registrationId !== boardScope.registrationId) missing();
}

export const boardStatuses = {
  queued: ['queued'],
  running: ['dispatched', 'running', 'waiting_local_directory'],
  finished: ['completed', 'failed', 'cancelled'],
};

function demoPage<T>(rows: T[], cursor: string | null, scope: unknown[], id: (row: T) => string) {
  const after = (row: T) => JSON.stringify([boardScope, timestamp, ...scope, id(row)]);
  const start = cursor === null ? 0 : rows.findIndex(row => after(row) === cursor) + 1;
  if (cursor !== null && (!start || start >= rows.length || start % demoPageSize !== 0)) {
    throw { code: 'demo.invalid-cursor', params: {} };
  }
  const items = rows.slice(start, start + demoPageSize);
  return { items, nextCursor: start + items.length < rows.length ? after(items[items.length - 1]) : null };
}

const pendingCategories: readonly LocalPendingCategory[] = ['verify', 'revise', 'continue'];
const pendingPageSize = 1;
const pendingCursorPattern = /^demo-pending-v1:(verify|revise|continue):([1-9]\d*)$/;

// 只返回摘要；不读取正文或文件，演示不产生任何写操作。
function pendingItems(category: LocalPendingCategory): LocalPendingItemVm[] {
  if (category === 'verify') {
    return [
      { kind: 'submission', remoteTaskId: statementId, operationId: '10000000-0000-4000-8000-000000000001', updatedAt: 1757379600, revision: 2, mode: 'explicit', state: 'unknown', step: 'conclusion' },
      { kind: 'submission', remoteTaskId: 'demo-reconciliation', operationId: '10000000-0000-4000-8000-000000000002', updatedAt: 1757379500, revision: 2, mode: 'explicit', state: 'intent', step: 'upload', field: 'report' },
    ];
  }
  if (category === 'revise') {
    return [
      { kind: 'submission', remoteTaskId: 'demo-classify', operationId: '10000000-0000-4000-8000-000000000003', updatedAt: 1757379400, revision: 2, mode: 'explicit', state: 'not_sent', step: 'upload', field: 'report' },
    ];
  }
  return [
    { kind: 'submission', remoteTaskId: 'demo-refund-api', operationId: '10000000-0000-4000-8000-000000000004', updatedAt: 1757379300, revision: 3, mode: 'explicit', state: 'ready', step: 'create_defect', ordinal: 0 },
  ];
}

type PendingSubmission = Extract<LocalPendingItemVm, { kind: 'submission' }>;

function pendingOperation(item: PendingSubmission): LocalPendingOperationVm {
  return {
    operationId: item.operationId,
    revision: item.revision,
    mode: item.mode,
    state: item.state,
    step: item.step,
    ...(item.field !== undefined ? { field: item.field } : {}),
    ...(item.ordinal !== undefined ? { ordinal: item.ordinal } : {}),
  };
}

function pendingMatches(item: PendingSubmission, query: LocalPendingDraftQuery) {
  if (item.remoteTaskId !== query.remoteTaskId || item.operationId !== query.operationId) return false;
  if (item.revision !== query.revision || item.step !== query.step) return false;
  if (item.step === 'upload') return item.field === query.field && query.ordinal === undefined;
  if (item.step === 'create_defect') return item.ordinal === query.ordinal && query.field === undefined;
  return query.field === undefined && query.ordinal === undefined;
}

function findPending(remoteTaskId: string): PendingSubmission | undefined {
  for (const category of pendingCategories) {
    const item = pendingItems(category).find((row): row is PendingSubmission =>
      row.kind === 'submission' && row.remoteTaskId === remoteTaskId);
    if (item) return item;
  }
  return undefined;
}

// 演示只读当前稿：与待处理摘要保持一致的操作身份和静态展示内容，不读写任何文件。
function pendingDraft(item: PendingSubmission, en: boolean): LocalPendingDraftVm {
  const operation = pendingOperation(item);
  if (item.remoteTaskId === statementId) {
    return {
      remoteTaskId: item.remoteTaskId,
      revision: item.revision,
      editGeneration: 0,
      manualOnly: false,
      operation,
      conclusion: 'fail',
      fields: [
        { key: 'summary', kind: 'text', value: en ? 'Month-end settlement comparison across stores' : '跨门店月末结算核对结果' },
        { key: 'discrepancy_count', kind: 'number', value: '3' },
        { key: 'report', kind: 'file', value: 'statement-summary.html' },
      ],
      reason: en ? 'Three stores reported settlement differences after local midnight.' : '三家门店在当地零点后结算存在差额。',
      note: en ? 'Refunds posted after midnight were not included.' : '零点后入账的退款未计入汇总。',
      attachments: [{ field: 'report', name: 'statement-summary.html', bytes: 4096 }],
      defects: [
        { ordinal: 0, title: en ? 'Post-midnight refunds missing from store totals' : '门店汇总漏计零点后入账的退款', severity: 'major', foundStage: 'test' },
        { ordinal: 1, title: en ? 'Store timezone label uses UTC instead of local time' : '门店时区标签使用 UTC 而非当地时间', severity: 'minor', foundStage: 'test' },
      ],
      bugIds: [],
      bugIdCount: 0,
    };
  }
  if (item.remoteTaskId === 'demo-reconciliation') {
    return {
      remoteTaskId: item.remoteTaskId,
      revision: item.revision,
      editGeneration: 0,
      manualOnly: false,
      operation,
      conclusion: 'pass',
      fields: [
        { key: 'summary', kind: 'text', value: en ? 'Settlement totals reconciled by store and order ID' : '已按门店和订单编号核对结算汇总' },
        { key: 'matched_store_count', kind: 'number', value: '12' },
        { key: 'report', kind: 'file', value: 'reconciliation.csv' },
      ],
      note: en ? 'All stores now close books at local midnight.' : '各门店已按当地零点划分账期。',
      attachments: [{ field: 'report', name: 'reconciliation.csv', bytes: 2048 }],
      defects: [],
      bugIds: [],
      bugIdCount: 0,
    };
  }
  if (item.remoteTaskId === 'demo-classify') {
    return {
      remoteTaskId: item.remoteTaskId,
      revision: item.revision,
      editGeneration: 0,
      manualOnly: false,
      operation,
      conclusion: 'fail',
      fields: [
        { key: 'summary', kind: 'text', value: en ? 'Support ticket classification draft' : '客服工单分类初稿' },
        { key: 'sample_count', kind: 'number', value: '48' },
        { key: 'report', kind: 'file', value: 'classification.md' },
      ],
      reason: en ? 'Ticket samples are missing the resolution field.' : '工单样本缺少处理结果字段。',
      attachments: [{ field: 'report', name: 'classification.md', bytes: 1024 }],
      defects: [
        { ordinal: 0, title: en ? 'Classification report omits resolved tickets' : '分类报告遗漏已解决工单', severity: 'critical', foundStage: 'dev' },
      ],
      bugIds: [],
      bugIdCount: 0,
    };
  }
  return {
    remoteTaskId: item.remoteTaskId,
    revision: item.revision,
    editGeneration: 0,
    manualOnly: false,
    operation,
    conclusion: 'fail',
    fields: [
      { key: 'summary', kind: 'text', value: en ? 'Refund retry fix verification' : '退款重试修复验证' },
      { key: 'defect_count', kind: 'number', value: '2' },
      { key: 'report', kind: 'file', value: 'refund-retry-report.md' },
    ],
    reason: en ? 'Retried requests can still deduct the balance twice.' : '重试请求仍可能重复扣减余额。',
    attachments: [{ field: 'report', name: 'refund-retry-report.md', bytes: 3072 }],
    defects: [
      { ordinal: 0, title: en ? 'Concurrent retries create duplicate refunds' : '并发重试产生重复退款', severity: 'blocker', foundStage: 'dev' },
      { ordinal: 1, title: en ? 'Retry response returns a new refund ID' : '重试响应返回了新的退款编号', severity: 'major', foundStage: 'dev' },
    ],
    bugIds: ['20000000-0000-4000-8000-000000000001', '20000000-0000-4000-8000-000000000002'],
    bugIdCount: 2,
  };
}

function pendingStart(category: LocalPendingCategory, cursor: string | null, rowCount: number) {
  if (cursor === null) return 0;
  const match = pendingCursorPattern.exec(cursor);
  if (!match || match[1] !== category) throw { code: 'demo.invalid-cursor', params: {} };
  const start = Number(match[2]);
  if (start >= rowCount) throw { code: 'demo.invalid-cursor', params: {} };
  return start;
}

export function demoManagementApi(language: () => DesktopLanguage): Partial<RuntimeApi> {
  function tasks(): ScheduledTaskVm[] {
    const en = language() === 'en';
    return [
      { id: 'demo-daily', title: en ? 'Daily project review' : '每日项目检查', mode: 'direct', enabled: true, sessionPolicy: 'continuous',
        schedule: { kind: 'Repeat', preset: 'Weekdays', hour: 9, minute: 0, timezone: 'Asia/Shanghai' }, status: 'enabled', nextAt: '2026-09-10T01:00:00Z' },
      { id: 'demo-weekly', title: en ? 'Weekly workflow review' : '每周工作流审阅', mode: 'workflow', enabled: false, sessionPolicy: 'new',
        schedule: { kind: 'Repeat', preset: { Weekly: { weekdays: ['Mon'] } }, hour: 10, minute: 0, timezone: 'Asia/Shanghai' }, status: 'paused', nextAt: null },
    ].map((task) => ({ ...task, projectId: DEMO_PROJECT_ID, workspaceName: workspace.name, createdAt: timestamp, updatedAt: timestamp, lastTriggerAt: timestamp, lastTriggerStatus: 'succeeded' } as ScheduledTaskVm));
  }
  function task(projectId: string, id: string) {
    return tasks().find((item) => item.projectId === projectId && item.id === id) ?? missing();
  }
  function occurrences(projectId: string, id: string): ScheduledOccurrenceVm[] {
    const item = task(projectId, id);
    return [0, 1].map((index) => ({ id: `${id}-${index}`, scheduledTaskId: id, scheduledAt: index ? '2026-09-08T01:00:00Z' : timestamp,
      triggerKind: index ? 'manual' : 'scheduled', status: 'succeeded', attempt: 1,
      taskId: item.mode === 'direct' ? 'mock-task' : reviewTaskId, runId: item.mode === 'workflow' && index ? 'run-051' : DEMO_RUN_ID,
      startedAt: index ? '2026-09-08T01:00:00Z' : timestamp, finishedAt: index ? '2026-09-08T01:03:00Z' : '2026-09-09T01:03:00Z' }));
  }
  function remoteProjects() {
    const en = language() === 'en';
    return {
      orders: { id: 'demo-orders', name: en ? 'Order center' : '订单中心',
        plan: { id: '9007199254740993', name: en ? 'September release' : '九月发布' } },
      platform: { id: 'demo-platform', name: en ? 'Developer platform' : '研发平台',
        plan: { id: '-7', name: en ? 'Pilot release' : '试点发布' } },
      support: { id: 'demo-support', name: en ? 'Customer support' : '客户服务', plan: null },
    };
  }
  // 固定顺序的轻量任务；只有用户打开对应 queued 行时才生成正文。
  function remoteTasks(): DemoTask[] {
    const en = language() === 'en';
    const { orders, platform, support } = remoteProjects();
    const inProgress = en ? 'In progress' : '进行中';
    const refund = {
      issueId: 'demo-refunds', issueKey: 'GB-201', issueStatus: inProgress,
      issueTitle: en ? 'Support partial refunds' : '支持订单部分退款',
      projectId: orders.id, projectName: orders.name, planId: orders.plan.id, planName: orders.plan.name,
    };
    const monthEnd = {
      issueId: 'demo-month-end', issueKey: 'GB-202', issueStatus: inProgress,
      issueTitle: en ? 'Reconcile month-end payments, partial refunds and settlement differences across stores in different time zones'
        : '核对不同时区门店月末跨日订单的支付流水、部分退款记录与结算差额，按门店汇总异常明细',
      projectId: orders.id, projectName: orders.name, planId: null, planName: null,
    };
    return [
      {
        issue: refund,
        item: { status: 'queued', remoteTaskId: 'demo-refund-api', round: 2,
          nodeName: en ? 'Revise refund API' : '修订退款接口', agentName: en ? 'Backend engineer' : '后端工程师' },
        preview: () => ({
          goal: en ? 'Prevent duplicate refunds when a request is retried.' : '避免重试请求导致重复退款。',
          materials: en ? ['Refund API contract', 'Failed retry example'] : ['退款接口约定', '重试失败样例'],
          requirements: en ? ['Return the original refund ID on retry.', 'Add a concurrent retry test.'] : ['重试时返回原退款编号。', '补充并发重试测试。'],
          feedback: en ? 'Sent back: two simultaneous requests reduced the balance twice.' : '上轮回退：两个并发请求导致余额被扣减两次。',
          content: en
            ? 'Fix the refund retry flow.\n\nGoal: Prevent duplicate refunds when a request is retried.\n\nRequirements:\n- Return the original refund ID on retry.\n- Add a concurrent retry test.\n\nPrevious round feedback: Sent back: two simultaneous requests reduced the balance twice.\n\nMaterials: Refund API contract; Failed retry example.'
            : '修复退款接口的重试流程。\n\n目标：避免重试请求导致重复退款。\n\n要求：\n- 重试时返回原退款编号。\n- 补充并发重试测试。\n\n上轮反馈：上轮回退：两个并发请求导致余额被扣减两次。\n\n参考材料：退款接口约定、重试失败样例。',
        }),
      },
      {
        issue: refund,
        item: { status: 'queued', remoteTaskId: 'demo-refund-form', round: 1,
          nodeName: en ? 'Design refund form' : '设计退款表单', agentName: en ? 'Product designer' : '产品设计师' },
        preview: () => ({
          goal: en ? 'Show the remaining refundable amount before confirmation.' : '确认退款前展示剩余可退金额。',
          materials: en ? ['Order details mockup'] : ['订单详情原型'],
          requirements: en ? ['Show how to correct an amount above the limit.'] : ['金额超限时提示如何调整。'],
          feedback: null,
          content: en
            ? 'Update the refund form design.\n\nGoal: Show the remaining refundable amount before confirmation.\n\nRequirements:\n- Show how to correct an amount above the limit.\n\nMaterial: Order details mockup.'
            : '更新退款表单的设计稿。\n\n目标：确认退款前展示剩余可退金额。\n\n要求：\n- 金额超限时提示如何调整。\n\n参考材料：订单详情原型。',
        }),
      },
      {
        issue: refund,
        item: { status: 'failed', remoteTaskId: 'demo-refund-check', round: 1,
          nodeName: en ? 'Check concurrent refunds' : '验证并发退款', agentName: en ? 'QA engineer' : '测试工程师' },
      },
      {
        issue: monthEnd,
        item: { status: 'queued', remoteTaskId: 'demo-reconciliation', round: 3,
          nodeName: en ? 'Verify settlement totals' : '复核结算汇总', agentName: en ? 'QA engineer' : '测试工程师' },
        preview: () => ({
          goal: en ? 'Check that each store closes its books at local midnight.' : '确认各门店按当地零点划分账期。',
          materials: en ? ['Month-end statement', 'Store time zones'] : ['月末账单', '门店时区表'],
          requirements: en ? ['Report discrepancies by store and order ID.'] : ['按门店和订单编号列出差额。'],
          feedback: en ? 'The last report omitted refunds posted after midnight.' : '上一版漏计了零点后入账的退款。',
          content: en
            ? 'Re-verify the month-end settlement totals.\n\nGoal: Check that each store closes its books at local midnight.\n\nRequirements:\n- Report discrepancies by store and order ID.\n\nPrevious round feedback: The last report omitted refunds posted after midnight.\n\nMaterials: Month-end statement; Store time zones.'
            : '重新复核月末结算汇总。\n\n目标：确认各门店按当地零点划分账期。\n\n要求：\n- 按门店和订单编号列出差额。\n\n上轮反馈：上一版漏计了零点后入账的退款。\n\n参考材料：月末账单、门店时区表。',
        }),
      },
      {
        issue: monthEnd,
        item: { status: 'running', remoteTaskId: statementId, round: 1,
          nodeName: en ? 'Compare store statements' : '比对门店账单', agentName: en ? 'Data analyst' : '数据分析师' },
      },
      {
        issue: { issueId: 'demo-project-review', issueKey: 'GB-203', issueStatus: en ? 'Done' : '已完成',
          issueTitle: demoTitle(reviewTaskId, language()), projectId: platform.id, projectName: platform.name,
          planId: platform.plan.id, planName: platform.plan.name },
        item: { status: 'completed', remoteTaskId: structureReviewId, round: 2,
          nodeName: en ? 'Review project structure' : '审阅项目结构', agentName: en ? 'Project reviewer' : '项目审阅员' },
      },
      {
        issue: { issueId: 'demo-service', issueKey: 'GB-204', issueStatus: inProgress,
          issueTitle: en ? 'Classify support tickets' : '整理客服工单分类', projectId: support.id, projectName: support.name },
        item: { status: 'waiting_local_directory', remoteTaskId: 'demo-classify', round: 1,
          nodeName: en ? 'Import ticket samples' : '导入工单样本', agentName: en ? 'Support specialist' : '客服专员' },
      },
    ];
  }
  function execution(remoteTaskId: string, runId: string | null): RemoteTaskVm {
    const { issue, item } = remoteTasks().find(row => row.item.remoteTaskId === remoteTaskId) ?? missing();
    return {
      id: remoteTaskId, issueRef: issue.issueId, status: item.status,
      workspaceId: workspace.id, title: issue.issueTitle, lastActivityAt: timestamp, kind: null,
      localTaskId: runId ? reviewTaskId : null, runId, projectId: runId ? DEMO_PROJECT_ID : null,
    };
  }
  // 远程 skill 同步演示：三个远端 skill（一个本地已存在、一个无更新时间），详情返回已剥离 frontmatter 的正文。
  function remoteSkills(): RemoteSkillListItemVm[] {
    const en = language() === 'en';
    return [
      { id: 'demo-skill-review', name: '项目代码评审流程规范助手', description: en ? 'Review project structure and record findings.' : '在代码提交后自动运行项目评审流程，逐项检查目录结构、关键链路与潜在风险点，并输出结构化评审结论与后续行动建议，支持多工作空间并行执行与结果归档。', localState: 'new', updatedAt: '2026-11-28T02:30:00Z' },
      { id: 'demo-skill-release', name: 'release-notes', description: en ? 'Draft release notes from merged changes and long running feature branches into a structured changelog.' : '依据已合并改动起草发布说明，并自动汇总长周期特性分支的变更记录。', localState: 'exists', updatedAt: '2026-11-20T09:00:00Z' },
      { id: 'demo-skill-board', name: 'issue-board-report', description: en ? 'Summarize the issue board into a progress report.' : '汇总需求看板并输出进展报告。', localState: 'new', updatedAt: null },
    ];
  }
  function remoteSkillBody(id: string) {
    const en = language() === 'en';
    if (id === 'demo-skill-release') {
      return en
        ? '# Release notes\n\n1. Collect merged changes from the current milestone.\n2. Group them into features, fixes and chores.\n3. Draft user-facing notes per group.\n\nKeep notes concise and avoid internal identifiers.\n'
        : '# 发布说明\n\n1. 收集当前里程碑已合并的改动。\n2. 按功能、修复与杂项分组。\n3. 为每组起草面向用户的说明。\n\n说明应保持精简，避免出现内部标识符。\n';
    }
    if (id === 'demo-skill-board') {
      return en
        ? '# Issue board report\n\n1. Read the requirement board columns.\n2. Summarize progress per column with counts.\n3. Highlight blocked items and their owners.\n\nOutput a short report suitable for the weekly sync.\n'
        : '# 看板报告\n\n1. 读取需求看板各列状态。\n2. 按列汇总进展与数量。\n3. 标出受阻项与负责人。\n\n输出一份适合周会同步的简短报告。\n';
    }
    return en
      ? '# Project review\n\n1. Read the project documentation.\n2. Inspect the relevant implementation.\n3. Record findings with file references.\n4. Verify the result.\n'
      : '# 项目审阅\n\n1. 阅读项目说明与设计文档。\n2. 检查相关实现。\n3. 记录问题及对应的文件位置。\n4. 验证结果。\n';
  }
  // 逐项 600ms 推进并推送进度；取消后剩余项记为 skipped（与后端「未开始项跳过」语义一致）。
  let nextPull = 0;
  let currentPull: number | undefined;
  let cancelledPull: number | undefined;
  return {
    async listScheduledTasks(projectId) { return tasks().filter((item) => !projectId || item.projectId === projectId); },
    async getScheduledTask(projectId, id) {
      const item = task(projectId, id);
      return { scheduledTaskId: id, projectId, content: item.title, attachmentNames: [], quotes: [], runMode: item.mode,
        workflowTemplateId: item.mode === 'workflow' ? 'default-lightweight' : null, directConfig: { agentType: 'claude-acp' },
        schedule: item.schedule, overlapPolicy: 'skip_when_running', sessionPolicy: item.mode === 'direct' ? 'continuous' : 'new', expectedUpdatedAt: item.updatedAt };
    },
    async listScheduledExecutionHistory(projectId, id, cursor, anchor) {
      const item = task(projectId, id);
      const groups = new Map<string, ScheduledOccurrenceVm[]>();
      for (const occurrence of occurrences(projectId, id)) {
        if (!occurrence.taskId || !occurrence.runId) continue;
        const key = `${occurrence.taskId}:${occurrence.runId}`;
        const group = groups.get(key);
        if (group) group.push(occurrence);
        else groups.set(key, [occurrence]);
      }
      const all = [...groups.values()].map((group) => {
        const latest = group[0];
        const oldest = group.at(-1) ?? latest;
        return {
          projectId,
          scheduledTaskId: id,
          taskId: latest.taskId!,
          runId: latest.runId!,
          firstAcceptedAt: oldest.startedAt ?? oldest.scheduledAt,
          lastAcceptedAt: latest.startedAt ?? latest.scheduledAt,
          occurrenceCount: group.length,
          latestOccurrenceId: latest.id,
          latestSummary: item.title,
          latestContentFingerprint: `demo:${id}`,
          availability: 'available' as const,
          run: {
            runId: latest.runId!,
            status: 'completed',
            outcome: 'succeeded',
            startedAt: oldest.startedAt ?? oldest.scheduledAt,
            updatedAt: latest.finishedAt ?? latest.scheduledAt,
            resumable: false,
          },
        };
      });
      const anchored = !cursor && anchor
        ? all.findIndex((history) => history.taskId === anchor.taskId && history.runId === anchor.runId)
        : -1;
      if (anchor && !cursor && anchored < 0) return missing();
      const start = cursor ? all.findIndex((history) => history.runId === cursor) + 1 : Math.max(0, anchored);
      if (cursor && !start) return missing();
      return { items: all.slice(start), nextCursor: null };
    },
    async getScheduledTaskDiagnostics(projectId, id) {
      return { scheduledTaskId: id, projectId, nextAt: task(projectId, id).nextAt, lastStatus: 'succeeded', runCount: 2, retryCount: 0, occurrences: occurrences(projectId, id) };
    },
    async getMulticaSettings() {
      return { bindingGeneration, enabled: true, toggleLocked: true, multicaBaseUrl: null, multicaAppUrl: null, patSet: true, daemonIdSet: true,
        workspaces: [{ ...workspace }], activeWorkspaceId: workspace.id, connected: true,
        connectedAccount: { name: 'Demo', email: 'demo@example.com' }, addressOverrideSet: false };
    },
    async requestMulticaWorkspaceSync() { /* Demo membership is fixed. */ },
    async getRemoteTaskOptions(query) {
      checkScope(query);
      const { projectId, cursor } = query;
      const projects = Object.values(remoteProjects());
      const project = projectId === null ? null : projects.find(row => row.id === projectId) ?? missing();
      const options = project === null ? projects.map(({ id, name }) => ({ id, name })) : project.plan ? [project.plan] : [];
      // The daemon contract returns the full workspace project list unpaginated.
      if (project === null) {
        if (cursor !== null) throw { code: 'demo.invalid-cursor', params: {} };
        return { ...optionsScope, projectId, items: options, nextCursor: null };
      }
      return { ...optionsScope, projectId, ...demoPage(options, cursor, ['options', projectId], row => row.id) };
    },
    async getRemoteTaskBoard(query) {
      checkScope(query);
      const { filter, projectId, planId, search, cursor, issueId } = query;
      if ((projectId === null && planId !== undefined) || (issueId !== null && cursor === null)) {
        throw { code: 'demo.invalid-query', params: {} };
      }
      const term = search.trim().toLowerCase();
      const matches = new Map<string, RemoteTaskGroupVm>();
      for (const { issue, item } of remoteTasks()) {
        if (filter !== 'all' && !boardStatuses[filter].includes(item.status)) continue;
        if (projectId !== null && projectId !== issue.projectId) continue;
        if (planId !== undefined && planId !== issue.planId) continue;
        if (issueId !== null && issueId !== issue.issueId) continue;
        if (term && !issue.issueKey?.toLowerCase().includes(term) && !issue.issueTitle.toLowerCase().includes(term)) continue;
        const group = matches.get(issue.issueId);
        if (group) group.tasks.push(item);
        else {
          const { projectId: _project, planId: _plan, ...header } = issue;
          matches.set(issue.issueId, { ...header, tasks: [item], nextCursor: null });
        }
      }
      const scope = { filter, projectId, planId, search };
      const page = demoPage([...matches.values()], issueId === null ? cursor : null, ['groups', scope], group => group.issueId);
      if (issueId !== null && !page.items.length) missing();
      const groups = page.items.map(group => {
        const tasks = demoPage(group.tasks, issueId === null ? null : cursor, ['tasks', scope, group.issueId], task => task.remoteTaskId);
        return { ...group, tasks: tasks.items, nextCursor: tasks.nextCursor };
      });
      return { ...boardScope, groups, nextCursor: page.nextCursor };
    },
    async previewRemoteQueuedTask(locator) {
      checkScope(locator);
      const task = remoteTasks().find(({ item }) => item.remoteTaskId === locator.remoteTaskId && item.status === 'queued');
      if (!task?.preview) return missing();
      return { ...boardScope, remoteTaskId: task.item.remoteTaskId, ...task.preview(), canExecute: false };
    },
    startRemoteQueuedTask() {
      return Promise.reject({ code: 'multica.node-delivery-unavailable', params: {} });
    },
    async listLocalPendingSubmissions(query) {
      if (query.workspaceId !== workspace.id || query.bindingGeneration !== bindingGeneration) missing();
      if (!pendingCategories.includes(query.category)) throw { code: 'demo.invalid-query', params: {} };
      if (query.registrationId !== undefined && query.registrationId !== boardScope.registrationId) missing();
      const rows = pendingItems(query.category);
      const start = pendingStart(query.category, query.cursor, rows.length);
      const items = rows.slice(start, start + pendingPageSize);
      const next = start + items.length;
      return {
        workspaceId: query.workspaceId,
        bindingGeneration: query.bindingGeneration,
        runtimeId: boardScope.runtimeId,
        registrationId: boardScope.registrationId,
        category: query.category,
        items,
        nextCursor: next < rows.length ? `demo-pending-v1:${query.category}:${next}` : null,
      };
    },
    async getLocalPendingDraft(query) {
      if (query.workspaceId !== workspace.id || query.bindingGeneration !== bindingGeneration) missing();
      if (query.registrationId !== undefined && query.registrationId !== boardScope.registrationId) missing();
      const item = findPending(query.remoteTaskId);
      if (!item || !pendingMatches(item, query)) throw { code: 'delivery.conflict', params: {} };
      return pendingDraft(item, language() === 'en');
    },
    async continueLocalPendingSubmission(request: ContinueLocalSubmissionRequest): Promise<ContinuedSubmissionVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async recordLocalManualCheck(request: RecordLocalManualCheckRequest): Promise<LocalManualCheckVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async reviewLocalDeliveryDefects(request: LocalDeliveryReviewRequest): Promise<LocalDeliveryReviewVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async confirmLocalDeliveryDefects(_request: LocalDeliveryTicketRequest): Promise<LocalDeliveryTicketVm> {
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async revokeLocalDeliveryDefects(_request: LocalDeliveryTicketRequest): Promise<LocalDeliveryTicketVm> {
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async submitLocalDelivery(request: SubmitLocalDeliveryRequest): Promise<SubmitLocalDeliveryVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async reviewLocalDeliverySupplement(request: LocalDeliverySupplementReviewRequest): Promise<LocalDeliverySupplementReviewVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async saveLocalDeliverySupplement(request: SaveLocalDeliverySupplementRequest): Promise<LocalSupplementSavedVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async reviewLocalDeliveryRevision(request: LocalDeliveryRevisionRequest): Promise<LocalDeliveryRevisionVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async saveLocalDeliveryRevision(request: SaveLocalDeliveryRevisionRequest): Promise<LocalRevisionSavedVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async reviewLocalDeliveryEdit(request: LocalDeliveryEditReviewRequest): Promise<LocalDeliveryEditReviewVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async saveLocalDeliveryEdit(request: SaveLocalDeliveryEditRequest): Promise<LocalDeliveryEditResultVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async getRemoteExecutionSummary(workspaceId) {
      return { bindingGeneration, workspaceId, syncComplete: workspaceId === workspace.id,
        tasks: workspaceId === workspace.id ? [execution(statementId, null)] : [] };
    },
    async getRemoteExecutionHistory(workspaceId) {
      return { bindingGeneration, workspaceId, syncComplete: workspaceId === workspace.id,
        tasks: workspaceId === workspace.id ? [execution(structureReviewId, DEMO_RUN_ID)] : [] };
    },
    async listRemoteSkills(_workspaceId) { return remoteSkills(); },
    async getRemoteSkillDetail(_workspaceId, skillId) {
      const item = remoteSkills().find((skill) => skill.id === skillId) ?? missing();
      return { id: item.id, name: item.name, description: item.description, content: remoteSkillBody(item.id) };
    },
    async cancelRemoteSkillPull(registration) { if (currentPull === registration) cancelledPull = registration; },
    async pullRemoteSkills(_workspaceId, skillIds, notify) {
      if (currentPull !== undefined) throw { code: 'multica.skill-pull-busy', params: {} };
      const registration = ++nextPull;
      currentPull = registration;
      try {
        notify({ kind: 'registered', registration });
        const results: RemoteSkillPullItemResultVm[] = [];
        for (let index = 0; index < skillIds.length; index++) {
          await new Promise((resolve) => setTimeout(resolve, 600));
          const item = remoteSkills().find((skill) => skill.id === skillIds[index]) ?? missing();
          const result: RemoteSkillPullItemResultVm = cancelledPull === registration
            ? { id: item.id, name: item.name, outcome: 'skipped', reason: 'multica.skill.cancelled' }
            : { id: item.id, name: item.name, outcome: item.localState === 'exists' ? 'overwritten' : 'created', reason: null };
          results.push(result);
          notify({ kind: 'progress', done: index + 1, total: skillIds.length, item: result });
        }
        return { results };
      } finally {
        currentPull = undefined;
      }
    },
  };
}
