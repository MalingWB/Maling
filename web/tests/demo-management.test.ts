import { describe, expect, it, vi } from 'vitest';
import { createDemoApi } from '../../marketing/demo/api';
import { demoPageFromHash } from '../../marketing/demo/routes';
import { demoSidebar } from '../../marketing/demo/fixtures';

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
  it('keeps mirrored requirements separate from running tasks and local history', async () => {
    const api = createDemoApi();
    await expect(api.requestMulticaWorkspaceSync()).resolves.toBeUndefined();
    const board = await api.getRemoteIssueBoard(null);
    const cards = board.boardsByWorkspace[board.workspaces[0].id].issues;
    const workspaceId = board.workspaces[0].id;
    const { tasks } = await api.getRemoteExecutionSummary(workspaceId);
    const history = await api.getRemoteExecutionHistory(workspaceId);
    expect(tasks.map(task => task.status)).toEqual(['running']);
    expect(history.tasks.some(task => task.status === 'completed')).toBe(true);
    const sidebar = demoSidebar((await api.getAppBootstrap()).preferences.language);
    for (const row of history.tasks) {
      const issue = cards.find(card => card.issueId === row.issueRef)!;
      expect(row.title).toBe(issue.title);
      if (!row.runId) continue;
      const local = sidebar.tasksByWorkspace[row.projectId!].find(task => task.taskId === row.localTaskId)!;
      const run = await api.getConversationRun(row.projectId!, row.localTaskId!, row.runId);
      expect.soft(row.title).toBe(local.title);
      expect.soft(row.status).toBe(run.runOutcome === 'failure' ? 'failed' : run.runStatus);
    }
    const review = cards.find(card => card.statusCategory === 'in_review');
    expect(review?.assigneeType).toBe('member');
    expect(tasks.some(task => task.issueRef === review?.issueId)).toBe(false);
    expect(cards.some(card => card.statusCategory === 'todo')).toBe(true);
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
      const completed = (await api.getRemoteExecutionHistory(workspaceId)).tasks.find(task => task.status === 'completed')!;
      const forbidden = { code: 'demo.operation-unavailable' };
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
