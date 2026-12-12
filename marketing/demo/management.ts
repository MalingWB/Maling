import type { RuntimeApi } from '@/api/client';
import type { DesktopLanguage, RemoteSkillListItemVm, RemoteSkillPullItemResultVm, RemoteTaskVm, ScheduledOccurrenceVm, ScheduledTaskVm } from '@/types';
import { DEMO_PROJECT_ID, DEMO_RUN_ID } from './fixtures';

const workspace = { id: 'demo-team', name: 'MALING', slug: 'maling', provider: 'claude-acp' };
const demoRuntimeId = 'demo-runtime';
const timestamp = '2026-09-09T01:00:00Z';
const missing = () => { throw { code: 'demo.resource-not-found', params: {} }; };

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
      taskId: item.mode === 'direct' ? 'mock-task' : 'demo-review', runId: item.mode === 'workflow' && index ? 'run-051' : DEMO_RUN_ID,
      startedAt: index ? '2026-09-08T01:00:00Z' : timestamp, finishedAt: index ? '2026-09-08T01:03:00Z' : '2026-09-09T01:03:00Z' }));
  }
  function issueTitles() {
    return language() === 'en'
      ? ['Add export options', 'Review configuration defaults', 'Document project structure', 'Investigate acceptance failure', 'Review design']
      : ['补充导出选项', '检查配置默认值', '整理项目结构说明', '排查验收失败原因', '审阅设计'];
  }
  function requirements(): RemoteTaskVm[] {
    const titles = issueTitles();
    return ['queued', 'running', 'completed', 'failed'].map((status, index) => ({ id: `demo-requirement-${index}`, issueRef: `demo-issue-${index}`, status,
      workspaceId: workspace.id, title: titles[index], requirement: null, lastActivityAt: timestamp,
      localTaskId: index > 1 ? 'demo-review' : null, runId: index > 1 ? index === 2 ? DEMO_RUN_ID : 'run-051' : null, projectId: index > 1 ? DEMO_PROJECT_ID : null,
      kind: null, readiness: null, attachments: [], dpmsLinkPending: false }));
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
  function issueBoard(workspaceId: string | null) {
    const titles = issueTitles();
    return {
      source: 'multica', bindingGeneration: 0, connected: true, authInvalidated: false, workspaces: [{ ...workspace }], lastActiveWorkspaceId: workspace.id,
      boardsByWorkspace: workspaceId !== null && workspaceId !== workspace.id ? {} : {
        [workspace.id]: {
          syncComplete: true,
          issues: ['todo', 'in_progress', 'done', 'blocked', 'in_review'].map((category, index) => ({
            issueId: `demo-issue-${index}`, issueKey: `GB-${101 + index}`, title: titles[index],
            statusCategory: category, status: category, statusName: null, position: index,
            assigneeType: index === 4 ? 'member' : 'agent', assigneeName: index === 4 ? 'Demo' : null,
            updatedAt: timestamp, kind: null,
          })),
        },
      },
    };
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
      return { bindingGeneration: 0, enabled: true, toggleLocked: true, multicaBaseUrl: null, multicaAppUrl: null, patSet: true, daemonIdSet: true,
        workspaces: [{ ...workspace }], activeWorkspaceId: workspace.id, connected: true,
        connectedAccount: { name: 'Demo', email: 'demo@example.com' }, addressOverrideSet: false };
    },
    async requestMulticaWorkspaceSync() { /* Demo membership is fixed. */ },
    async getRemoteIssueBoard(workspaceId) { return issueBoard(workspaceId); },
    async getRemoteExecutionSummary(workspaceId) {
      return { bindingGeneration: 0, workspaceId, runtimeId: workspaceId === workspace.id ? demoRuntimeId : null, syncComplete: workspaceId === workspace.id, tasks: requirements().filter(task => task.workspaceId === workspaceId && task.status !== 'completed' && task.status !== 'failed') };
    },
    async getRemoteExecutionHistory(workspaceId) {
      return { bindingGeneration: 0, workspaceId, runtimeId: workspaceId === workspace.id ? demoRuntimeId : null, syncComplete: workspaceId === workspace.id, tasks: requirements().filter(task => task.workspaceId === workspaceId && (task.status === 'completed' || task.status === 'failed')) };
    },
    async getRemoteTaskRequirement(id, workspaceId, bindingGeneration, expectedIssueId, expectedRuntimeId) {
      if (bindingGeneration !== 0 || (expectedRuntimeId !== undefined && expectedRuntimeId !== demoRuntimeId)) return missing();
      const item = requirements().find((item) => item.id === id && item.workspaceId === workspaceId && item.issueRef === expectedIssueId) ?? missing();
      return { ...item, requirement: item.title };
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
