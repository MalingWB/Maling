import { describe, expect, it, vi } from 'vitest';
import { createDemoApi } from '../../marketing/demo/api';
import { demoPageFromHash } from '../../marketing/demo/routes';

describe('demo management read contracts', () => {
  it('routes management pages and schedule creation without a server rewrite', () => {
    for (const kind of ['remote-tasks', 'scheduled-tasks', 'scheduled-task-create']) expect(demoPageFromHash(`#${kind}`)).toEqual({ kind });
    expect(demoPageFromHash('#scheduled-task-detail?id=demo-weekly')).toEqual({ kind: 'scheduled-task-detail', projectId: 'default', scheduledTaskId: 'demo-weekly' });
  });
  it('provides isolated schedule definitions, accepted Run history and valid conversation links', async () => {
    const api = createDemoApi();
    const tasks = await api.listScheduledTasks(null);
    expect(tasks.map((item) => item.mode)).toEqual(['direct', 'workflow']);
    for (const task of tasks) {
      expect(await api.getScheduledTask('default', task.id)).toMatchObject({ schedule: task.schedule, runMode: task.mode });
      const page = await api.listScheduledExecutionHistory('default', task.id);
      expect(page.items.length).toBeGreaterThan(0);
      for (const history of page.items) expect(await api.getConversationRun('default', history.taskId, history.runId)).toBeTruthy();
      expect(await api.getScheduledTaskDiagnostics('default', task.id)).toMatchObject({ runCount: 2 });
    }
    tasks[0].title = 'changed';
    expect((await api.listScheduledTasks(null))[0].title).not.toBe('changed');
    await expect(api.getScheduledTask('other', tasks[0].id)).rejects.toMatchObject({ code: 'demo.resource-not-found' });
  });
  it('exposes four requirement states and reads only the selected requirement', async () => {
    const api = createDemoApi();
    await expect(api.requestMulticaWorkspaceSync()).resolves.toBeUndefined();
    const board = await api.getRemoteIssueBoard(null);
    const cards = board.boardsByWorkspace[board.workspaces[0].id].issues;
    const workspaceId = board.workspaces[0].id;
    const { tasks } = await api.getRemoteExecutionSummary(workspaceId);
    const history = await api.getRemoteExecutionHistory(workspaceId);
    expect(tasks.map(task => task.status)).toEqual(['queued', 'running']);
    expect(history.tasks.map(task => task.status)).toEqual(['completed', 'failed']);
    const review = cards.find(card => card.statusCategory === 'in_review');
    expect(review?.assigneeType).toBe('member');
    expect(tasks.some(task => task.issueRef === review?.issueId)).toBe(false);
    expect(tasks.every((item) => item.requirement === null)).toBe(true);
    expect((await api.getRemoteTaskRequirement(tasks[0].id, tasks[0].workspaceId, board.bindingGeneration, tasks[0].issueRef)).requirement).toBe(tasks[0].title);
    await expect(api.getRemoteTaskRequirement(tasks[0].id, workspaceId, board.bindingGeneration + 1, tasks[0].issueRef)).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.getRemoteTaskRequirement(tasks[0].id, 'other', board.bindingGeneration, tasks[0].issueRef)).rejects.toMatchObject({ code: 'demo.resource-not-found' });
  });
  it('reads fake source control and run files while rejecting arbitrary paths and writes', async () => {
    const api = createDemoApi();
    expect(await api.getGitCapability('default')).toMatchObject({ status: 'ready' });
    expect((await api.getSourceControlSnapshot('default', '/default')).status.staged.length).toBeGreaterThan(0);
    const locator = { projectId: 'default', taskId: 'demo-review', runId: 'run-052', roundId: 'round-002', nodeId: 'dev-test', attemptId: 'attempt-001' };
    const root = await api.listConversationDirectory(locator);
    const files = await api.listConversationDirectory({ ...locator, relativePath: root[0].relativePath });
    expect(await api.readConversationDirectoryFile({ ...locator, relativePath: files[0].relativePath })).toMatchObject({ kind: 'text', editable: false });
    await expect(api.readConversationDirectoryFile({ ...locator, relativePath: '../../secret' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.listConversationDirectory({ ...locator, runId: 'other' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockRejectedValue(new Error('unexpected demo network request'));
    try {
      const board = await api.getRemoteIssueBoard(null);
      const workspaceId = board.workspaces[0].id;
      const { tasks } = await api.getRemoteExecutionSummary(workspaceId);
      const queued = tasks.find(task => task.status === 'queued')!;
      const completed = (await api.getRemoteExecutionHistory(workspaceId)).tasks.find(task => task.status === 'completed')!;
      const forbidden = { code: 'demo.operation-unavailable' };
      await expect(api.startRemoteConversationRun({ projectId: 'default', content: queued.title, runMode: 'auto' }, queued.id, workspaceId, [], board.bindingGeneration, queued.issueRef)).rejects.toMatchObject(forbidden);
      await expect(api.rerunRemoteIssue(workspaceId, completed.issueRef!, board.bindingGeneration)).rejects.toMatchObject(forbidden);
      await expect(api.removeRemoteCompletedTask(completed.id, workspaceId, board.bindingGeneration, { projectId: completed.projectId!, taskId: completed.localTaskId!, runId: completed.runId! }, 'demo')).rejects.toMatchObject(forbidden);
      expect(fetchSpy).not.toHaveBeenCalled();
    } finally {
      fetchSpy.mockRestore();
    }
    for (const method of ['createScheduledTask', 'updateScheduledTask', 'deleteScheduledTask', 'setScheduledTaskEnabled', 'runScheduledTaskNow', 'disconnectMultica', 'setActiveMulticaWorkspace', 'executeGitMutation', 'startGitOperation', 'openConversationDirectoryPathInFileManager'] as const) {
      await expect(Reflect.apply(api[method], api, [])).rejects.toMatchObject({ code: 'demo.operation-unavailable' });
    }
  });
});
