import type { RuntimeApi } from '@/api/client';
import type {
  ContentVm, ConversationRunLocatorVm, DesktopLanguage, DraftFieldVm, LocalDeliveryDraftVm, LocalDeliveryFileExportRequest,
  LocalDeliveryFileRequest, LocalDeliveryReviewRequest, LocalManualCheckVm, LocalPendingAttachmentVm, LocalPendingCategory,
  LocalPendingItemVm, LocalRunDeliveryVm, RecordLocalManualCheckRequest, RemoteBoardTaskVm, RemoteOutputFieldVm, RemoteQueueLocator, RemoteQueuePreviewVm,
  RemoteSkillListItemVm, RemoteSkillPullItemResultVm, RemoteTaskBoardQuery, RemoteTaskGroupVm, RemoteTaskOptionsQuery,
  RemoteTaskVm, SaveLocalDeliveryRequest, ScheduledOccurrenceVm, ScheduledTaskVm, StartRemoteTaskRequest,
} from '@/types';
import { DEMO_DELIVERY_TASK_ID, DEMO_PROJECT_ID, DEMO_RUN_ID, demoTitle } from './fixtures';
import { missing } from './history-query';

const reviewTaskId = 'demo-review';
export const workspace = { id: 'demo-team', name: 'MALING', slug: 'maling', provider: 'claude-acp' };
export const bindingGeneration = 0;
export const optionsScope = { workspaceId: workspace.id, bindingGeneration, registrationId: 'demo-registration' };
/** A node's output fields as the server would list them. */
const outputFields = (names: string[]): RemoteOutputFieldVm[] =>
  names.map((name, index) => ({ key: `field-${index + 1}`, name, kind: 'text', required: true }));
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
  preview?: () => Omit<RemoteQueuePreviewVm, keyof RemoteQueueLocator | 'execution'>;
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

const pendingCategories: readonly LocalPendingCategory[] = ['draft', 'verify', 'revise'];
const pendingPageSize = 1;
const pendingCursorPattern = /^demo-pending-v1:(verify|revise):([1-9]\d*)$/;

// 只返回摘要；不读取正文或文件，演示不产生任何写操作。
function pendingItems(category: LocalPendingCategory): LocalPendingItemVm[] {
  if (category === 'draft') return [];
  if (category === 'verify') {
    return [
      // 停在上传且已建过一条缺陷：抽屉里同时出现“可能产生重复”和“将新建缺陷”。
      { kind: 'submission', remoteTaskId: statementId, updatedAt: 1757379600, revision: 2, state: 'unknown', step: 'upload', field: 'report', resubmittable: false, detail: { code: 'delivery.upload_unknown', field: 'report' } },
      // 结果不明后已释放本次执行：抽屉显示新停因的说明，不再提示可能重复。
      { kind: 'submission', remoteTaskId: 'demo-reconciliation', updatedAt: 1757379500, revision: 2, state: 'unknown', step: 'upload', field: 'report', resubmittable: false, detail: { code: 'delivery.released' } },
    ];
  }
  return [
    { kind: 'submission', remoteTaskId: 'demo-classify', updatedAt: 1757379400, revision: 2, state: 'failed', step: 'upload', field: 'report', resubmittable: true, detail: { code: 'delivery.upload_rejected', field: 'report' } },
  ];
}

type PendingSubmission = Extract<LocalPendingItemVm, { kind: 'submission' }>;

function findPending(remoteTaskId: string): PendingSubmission | undefined {
  for (const category of pendingCategories) {
    const item = pendingItems(category).find((row): row is PendingSubmission =>
      row.kind === 'submission' && row.remoteTaskId === remoteTaskId);
    if (item) return item;
  }
  return undefined;
}

// 演示只读当前稿：与待处理摘要保持一致的状态和静态展示内容，不读写任何文件。
function pendingDraft(item: PendingSubmission, en: boolean): LocalDeliveryDraftVm {
  // 只有待修订行可写、可重提，用来在浏览器里检查表单布局；演示的所有写命令仍然拒绝。
  const resubmittable = item.resubmittable;
  const base = {
    remoteTaskId: item.remoteTaskId,
    revision: item.revision,
    missingResult: false,
    submission: { state: item.state, step: item.step, field: item.field, detail: item.detail },
    bugIds: [],
    bugIdCount: 0,
    confirmed: false,
    writable: resubmittable,
    resubmittable,
  };
  const file = (key: string, current: string): DraftFieldVm =>
    ({ key, kind: 'file', required: true, options: [], current, frozen: true });
  const editable = (key: string, kind: 'text' | 'number', current: string | number): DraftFieldVm =>
    ({ key, kind, required: true, options: [], current, frozen: false });
  if (item.remoteTaskId === statementId) {
    const created = en ? 'Post-midnight refunds missing from store totals' : '门店汇总漏计零点后入账的退款';
    return {
      ...base,
      conclusion: 'fail',
      fields: [
        editable('summary', 'text', en ? 'Month-end settlement comparison across stores' : '跨门店月末结算核对结果'),
        editable('discrepancy_count', 'number', 3),
        file('report', 'statement-summary.html'),
      ],
      reason: en ? 'Three stores reported settlement differences after local midnight.' : '三家门店在当地零点后结算存在差额。',
      note: en ? 'Refunds posted after midnight were not included.' : '零点后入账的退款未计入汇总。',
      attachments: [{ field: 'report', name: 'statement-summary.html', bytes: 4096, independent: false }],
      defects: [
        { ordinal: 0, title: created, severity: 'major', foundStage: 'test',
          description: en ? '1. Post a refund after local midnight.\n2. The store total does not include it.' : '1. 在当地零点后入账一笔退款。\n2. 门店汇总未计入这笔退款。' },
        { ordinal: 1, title: en ? 'Store timezone label uses UTC instead of local time' : '门店时区标签使用 UTC 而非当地时间', severity: 'minor', foundStage: 'test' },
      ],
      created: [{ kind: 'defect', ordinal: 0, title: created }],
    };
  }
  if (item.remoteTaskId === 'demo-reconciliation') {
    return {
      ...base,
      conclusion: 'pass',
      fields: [
        editable('summary', 'text', en ? 'Settlement totals reconciled by store and order ID' : '已按门店和订单编号核对结算汇总'),
        editable('matched_store_count', 'number', 12),
        file('report', 'reconciliation.csv'),
      ],
      note: en ? 'All stores now close books at local midnight.' : '各门店已按当地零点划分账期。',
      attachments: [{ field: 'report', name: 'reconciliation.csv', bytes: 2048, independent: false }],
      defects: [],
      created: [],
    };
  }
  return {
    ...base,
    conclusion: 'fail',
    fields: [
      editable('summary', 'text', en ? 'Support ticket classification draft' : '客服工单分类初稿'),
      editable('sample_count', 'number', 48),
      file('report', 'classification.md'),
    ],
    reason: en ? 'Ticket samples are missing the resolution field.' : '工单样本缺少处理结果字段。',
    attachments: [{ field: 'report', name: 'classification.md', bytes: 1024, independent: false }],
    defects: [
      { ordinal: 0, title: en ? 'Classification report omits resolved tickets' : '分类报告遗漏已解决工单', severity: 'critical', foundStage: 'dev',
        description: en ? 'Filter the sample by status "resolved" and compare the counts with the report.' : '按状态“已解决”筛选样本，与报告中的数量对比。' },
    ],
    created: [],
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
          outputFields: outputFields(en ? ['Return the original refund ID on retry.', 'Add a concurrent retry test.'] : ['重试时返回原退款编号。', '补充并发重试测试。']),
          handoff: en ? 'Sent back: two simultaneous requests reduced the balance twice.' : '上轮回退：两个并发请求导致余额被扣减两次。',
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
          outputFields: outputFields(en ? ['Show how to correct an amount above the limit.'] : ['金额超限时提示如何调整。']),
          handoff: null,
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
          outputFields: outputFields(en ? ['Report discrepancies by store and order ID.'] : ['按门店和订单编号列出差额。']),
          handoff: en ? 'The last report omitted refunds posted after midnight.' : '上一版漏计了零点后入账的退款。',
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
  // ── The delivery of the task this machine executed, reviewed from its conversation ──
  const DELIVERY_REVISION = 2;
  /** Set once the user submits: the local copies are recycled and only the remote links remain. */
  let deliverySubmitted = false;
  const remoteFile = (name: string) => `https://m.example/demo-team/tasks/${DEMO_DELIVERY_TASK_ID}/files/${name}`;
  /** The samples are listed on their own in the manifest: no field references them, so they are known by name. */
  const samples = 'ticket-samples.zip';
  function deliveryAttachments(): LocalPendingAttachmentVm[] {
    const files: LocalPendingAttachmentVm[] = [
      { field: 'report', name: 'settlement-summary.md', bytes: 1840, independent: false },
      { field: 'evidence', name: 'refund-chart.png', bytes: 9640, independent: false },
      { field: samples, name: samples, bytes: 48_128, independent: true },
    ];
    // Nothing is on Multica before the submission is accepted.
    return files.map(file => ({ ...file, markdownUrl: deliverySubmitted ? remoteFile(file.name) : null }));
  }
  function deliveryDraft(en: boolean): LocalDeliveryDraftVm {
    const files = deliveryAttachments();
    const file = (attachment: LocalPendingAttachmentVm): DraftFieldVm =>
      ({ key: attachment.field, kind: 'file', required: true, options: [], current: attachment.name, frozen: true });
    return {
      remoteTaskId: DEMO_DELIVERY_TASK_ID, revision: DELIVERY_REVISION, missingResult: false, conclusion: 'pass', requireOutput: true,
      fields: [
        { key: 'summary', name: en ? 'Summary' : '核对说明', kind: 'text', required: true, options: [], frozen: false,
          current: en ? 'Totals reconciled by store and order ID' : '已按门店和订单编号核对结算汇总' },
        { key: 'matched_store_count', name: en ? 'Matched stores' : '对账一致门店数', kind: 'number', required: true, options: [], frozen: false, current: 12 },
        ...files.filter(attachment => !attachment.independent).map(file),
      ],
      note: en ? 'Three stores still differ after local midnight; the chart shows by how much.' : '三家门店在当地零点后仍有差额，见图表。',
      attachments: files, defects: [], bugIds: [], bugIdCount: 0, confirmed: false,
      // The draft waits for the user to submit it; an accepted one is a record that can only be viewed.
      submission: deliverySubmitted ? { state: 'accepted' } : { state: 'none' },
      created: [], writable: !deliverySubmitted, resubmittable: !deliverySubmitted,
    };
  }
  /** A single-series bar chart of the differences per store, drawn as the PNG the agent would have attached. */
  function settlementChart(en: boolean): string {
    if (typeof document === 'undefined') return '';
    const canvas = document.createElement('canvas');
    canvas.width = 640; canvas.height = 360;
    const context = canvas.getContext('2d');
    if (!context) return '';
    const stores = en ? ['Store A', 'Store B', 'Store C', 'Other 9 stores'] : ['门店 A', '门店 B', '门店 C', '其余 9 家'];
    const values = [3, 5, 2, 0];
    const left = 56, bottom = 300, top = 64, step = (canvas.width - left - 24) / stores.length;
    const barWidth = 44, max = 6;
    context.fillStyle = '#ffffff'; context.fillRect(0, 0, canvas.width, canvas.height);
    context.fillStyle = '#1f2937'; context.font = '600 18px sans-serif'; context.textAlign = 'left';
    context.fillText(en ? 'Differences after local midnight, by store' : '当地零点后的差额（按门店）', left, 36);
    context.strokeStyle = '#d1d5db'; context.lineWidth = 1;
    context.beginPath(); context.moveTo(left, bottom + 0.5); context.lineTo(canvas.width - 24, bottom + 0.5); context.stroke();
    context.font = '14px sans-serif';
    stores.forEach((store, index) => {
      const height = values[index] / max * (bottom - top);
      const x = left + index * step + (step - barWidth) / 2;
      if (height > 0) {
        context.fillStyle = '#5b7cfa';
        context.beginPath();
        context.roundRect(x, bottom - height, barWidth, height, [4, 4, 0, 0]);
        context.fill();
      }
      context.fillStyle = '#374151'; context.textAlign = 'center';
      context.fillText(String(values[index]), x + barWidth / 2, bottom - height - 8);
      context.fillText(store, x + barWidth / 2, bottom + 22);
    });
    return canvas.toDataURL('image/png');
  }
  /** The local copies as the desktop reads them; null once the field is unknown. */
  function deliveryFileContent(field: string, en: boolean): ContentVm | null {
    const report = en
      ? '# Store settlement summary\n\nTwelve stores reconcile with the order ledger. Three report differences after local midnight.\n\n| Store | Order ID | Difference |\n| --- | --- | --- |\n| Store A | 10412 | -3 |\n| Store B | 10431 | -5 |\n| Store C | 10458 | -2 |\n\nRefunds posted after midnight were not included in the store totals.\n'
      : '# 门店结算汇总\n\n12 家门店与订单流水一致，3 家在当地零点后存在差额。\n\n| 门店 | 订单编号 | 差额 |\n| --- | --- | --- |\n| 门店 A | 10412 | -3 |\n| 门店 B | 10431 | -5 |\n| 门店 C | 10458 | -2 |\n\n零点后入账的退款未计入门店汇总。\n';
    if (field === 'report') return { title: 'settlement-summary.md', kind: 'remote-delivery-file', content: report,
      metadata: { encoding: 'text', mimeType: 'text/markdown', size: new TextEncoder().encode(report).length } };
    if (field === 'evidence') {
      const content = settlementChart(en);
      return { title: 'refund-chart.png', kind: 'remote-delivery-file', content: content,
        metadata: { encoding: 'binary', mimeType: 'image/png', size: Math.floor(content.length * 3 / 4) } };
    }
    if (field === samples) return { title: samples, kind: 'remote-delivery-file', content: '',
      metadata: { encoding: 'binary', mimeType: 'application/zip', size: 48_128 } };
    return null;
  }
  function ownDelivery(locator: RemoteQueueLocator, revision: number) {
    // An accepted delivery recycled its local copies.
    return locator.remoteTaskId === DEMO_DELIVERY_TASK_ID && revision === DELIVERY_REVISION && !deliverySubmitted;
  }
  /** The browser stands in for the desktop's file write: the same bytes leave as a download. */
  function download(content: ContentVm) {
    if (typeof document === 'undefined') return;
    const mimeType = (content.metadata as { mimeType?: string } | null)?.mimeType;
    const url = content.content.startsWith('data:')
      ? content.content : URL.createObjectURL(new Blob([content.content], { type: mimeType ?? 'application/octet-stream' }));
    const anchor = document.createElement('a');
    anchor.href = url;
    anchor.download = content.title;
    anchor.click();
    if (!url.startsWith('data:')) URL.revokeObjectURL(url);
  }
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
      return { ...boardScope, groups, execution: 'gateway', nextCursor: page.nextCursor };
    },
    async getRemoteIssueProgress(locator) {
      if (locator.workspaceId !== workspace.id || locator.bindingGeneration !== bindingGeneration
        || locator.registrationId !== boardScope.registrationId || locator.runtimeId !== boardScope.runtimeId) missing();
      const en = language() === 'en';
      const rows = remoteTasks().filter(row => row.issue.issueId === locator.issueId);
      if (!rows.length) return missing();
      const nodes: import('../../web/src/types').RemoteFlowNodeVm[] = rows.map(({ item }) => ({
        id: item.remoteTaskId, name: item.nodeName, executor: item.agentName, round: item.round,
        state: item.status === 'queued' ? 'dispatched' : item.status === 'completed' ? 'done' : item.status === 'failed' ? 'cancelled' : item.status,
        held: false, requireOutput: false, outputFields: [],
      }));
      if (rows.some(({item}) => item.remoteTaskId === 'demo-refund-api')) nodes.push({
        id: 'refund-verification', name: en ? 'Testing' : '测试', state: 'pending', round: 1, held: false, requireOutput: true, outputFields: [],
        instructions: en ? 'Verify the refund after implementation.' : '开发完成后核对退款结果。',
      });
      return { ...locator, nodes };
    },
    async previewRemoteQueuedTask(locator) {
      checkScope(locator);
      const task = remoteTasks().find(({ item }) => item.remoteTaskId === locator.remoteTaskId && item.status === 'queued');
      if (!task?.preview) return missing();
      // The demo has no execution gateway, so every task only previews.
      return { ...boardScope, remoteTaskId: task.item.remoteTaskId, ...task.preview(), execution: 'gateway' };
    },
    startRemoteQueuedTask(request: StartRemoteTaskRequest) {
      // One task shows how an input this device cannot take is reported; the demo executes nothing.
      if (request.locator.remoteTaskId === 'demo-refund-form') {
        return Promise.reject({ code: 'multica.inputs-unavailable', params: { reason: 'too_large' } });
      }
      return Promise.reject({ code: 'multica.node-delivery-unavailable', params: {} });
    },
    // The conversation of the executed task resolves its delivery by the local run, as the desktop does.
    async getLocalDeliveryState(run: ConversationRunLocatorVm): Promise<LocalRunDeliveryVm | null> {
      if (run.projectId !== DEMO_PROJECT_ID || run.taskId !== DEMO_DELIVERY_TASK_ID || run.runId !== DEMO_RUN_ID) return null;
      const { revision, conclusion, missingResult, confirmed, resubmittable, submission } = deliveryDraft(language() === 'en');
      return { locator: { ...boardScope, remoteTaskId: DEMO_DELIVERY_TASK_ID }, delivery: { revision, conclusion, missingResult, confirmed, resubmittable, submission } };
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
    // 只读：核对作用域与版本后返回当前稿。
    async reviewLocalDelivery(request: LocalDeliveryReviewRequest): Promise<LocalDeliveryDraftVm> {
      checkScope(request.locator);
      const en = language() === 'en';
      if (request.locator.remoteTaskId === DEMO_DELIVERY_TASK_ID) {
        if (request.revision !== DELIVERY_REVISION) throw { code: 'delivery.conflict', params: {} };
        return deliveryDraft(en);
      }
      const item = findPending(request.locator.remoteTaskId);
      if (!item || item.revision !== request.revision) throw { code: 'delivery.conflict', params: {} };
      return pendingDraft(item, en);
    },
    // The local copies of the delivery files, for the conversation's right workspace.
    async readLocalDeliveryFile(request: LocalDeliveryFileRequest): Promise<ContentVm> {
      checkScope(request.locator);
      if (!ownDelivery(request.locator, request.revision)) throw { code: 'delivery.not_found', params: {} };
      return deliveryFileContent(request.field, language() === 'en') ?? missing();
    },
    async exportLocalDeliveryFile(request: LocalDeliveryFileExportRequest): Promise<void> {
      checkScope(request.locator);
      if (!ownDelivery(request.locator, request.revision)) throw { code: 'delivery.not_found', params: {} };
      download(deliveryFileContent(request.field, language() === 'en') ?? missing());
    },
    // 演示不写入：核对作用域后一律拒绝。
    async saveLocalDelivery(request: SaveLocalDeliveryRequest): Promise<LocalDeliveryDraftVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async confirmLocalDeliveryDefects(request: LocalDeliveryReviewRequest): Promise<LocalDeliveryDraftVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async revokeLocalDeliveryDefects(request: LocalDeliveryReviewRequest): Promise<LocalDeliveryDraftVm> {
      checkScope(request.locator);
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async submitLocalDelivery(request: LocalDeliveryReviewRequest): Promise<LocalDeliveryDraftVm> {
      checkScope(request.locator);
      const notResubmittable = { code: 'delivery.not_resubmittable', params: {} };
      // Submitting the conversation's delivery recycles the local copies; the sheet rereads the replaced
      // draft and finds it accepted, with only the remote links left.
      if (request.locator.remoteTaskId === DEMO_DELIVERY_TASK_ID) {
        if (deliverySubmitted) throw notResubmittable;
        deliverySubmitted = true;
        throw { code: 'delivery.conflict', params: {} };
      }
      // A listed result the desktop would not take again is refused the way the desktop refuses it.
      const item = findPending(request.locator.remoteTaskId);
      if (item && !item.resubmittable) throw notResubmittable;
      throw { code: 'delivery.authority_unavailable', params: {} };
    },
    async recordLocalManualCheck(request: RecordLocalManualCheckRequest): Promise<LocalManualCheckVm> {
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
