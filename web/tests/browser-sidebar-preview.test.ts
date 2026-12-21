/** @vitest-environment jsdom */
import { afterEach, expect, it, vi } from 'vitest';

afterEach(() => { history.replaceState(null, '', '/'); vi.resetModules(); });

it('serves searchable scoped sessions and paged summaries only in the sidebar preview', async () => {
  history.replaceState(null, '', '/chat?sidebar=preview');
  const { browserApi: api } = await import('@/api/browser');
  const ws = await api.getConversationWorkspaces();
  expect(ws).toHaveLength(4);
  expect((await api.getConversationSidebarBootstrap()).workspaces).toEqual(ws);
  const recent = await api.getConversationRecentTaskPage(null, 7);
  const next = await api.getConversationRecentTaskPage(recent.nextCursor, 7);
  expect(new Set([...recent.tasks, ...next.tasks].map(t => t.taskUuid)).size).toBe(14);
  expect(new Set(recent.tasks.map(t => t.runMode))).toEqual(new Set(['direct', 'workflow', 'auto']));
  for (const task of recent.tasks) {
    const owner = ws.find(w => w.projectId === task.projectId)!;
    expect(task.workspaceName).toBe(owner.name);
    const run = await api.getConversationRun(task.projectId, task.taskId, task.latestRun!.runId);
    expect(run).toMatchObject({ projectId: owner.projectId, taskUuid: task.taskUuid, runMode: task.runMode, runStatus: task.latestRun!.status });
    const leaf = run.sessionTree.rounds[0].nodes[0].attempts[0];
    expect(leaf.runtimeDisplay.code).toBe(run.runOutcome === 'success' ? 'success' : run.runStatus);
    expect(leaf.lifecycle?.acp.turnError ?? null).toBeNull();
    const session = await api.getAcpSession(task.projectId, task.taskId, run.runId, 'round-001', 'dev', 'attempt-001');
    expect(session?.events[0].content).toBe(task.title);
  }
  expect((await api.searchConversationTasks('超长标题')).map(t => t.workspaceName).sort()).toEqual(ws.map(w => w.name).sort());
});

it('leaves the ordinary browser workspace and its existing examples alone', async () => {
  const { browserApi } = await import('@/api/browser');
  expect(await browserApi.getConversationWorkspaces()).toHaveLength(1);
  expect(await browserApi.searchConversationTasks('超长标题')).toHaveLength(0);
});

it('reopens a Direct chat with the role from the first turn, then retains an explicit clear', async () => {
  history.replaceState(null, '', '/chat?sidebar=preview');
  const { browserApi: api } = await import('@/api/browser');
  const role = { profileId: 'profile-a', name: 'Architect', content: 'Role definition' };
  const {run} = await api.createConversationRun({ projectId: 'default', runMode: 'direct', content: 'first', role });
  const locator = [run.projectId, run.taskId, run.runId, 'round-001', 'dev', 'attempt-001'] as const;
  const session = await api.getAcpSession(...locator);
  expect(session?.activeRole).toEqual(role);
  expect(session?.cwd).toBe('/default');
  expect((await api.getAgentCommandCatalog(session!.provider, session!.cwd!))?.skillCommands?.length).toBeGreaterThan(0);
  await api.submitConversationPrompt(...locator, { displayText: 'next', role: null, quotes: [] });
  const reopened = await api.getAcpSession(...locator);
  expect(reopened?.activeRole).toBeNull();
  expect(reopened?.events.at(-1)?.content).toBe('next');
});

it('returns saved connection names in run snapshots only after an explicit binding', async () => {
  history.replaceState(null, '', '/chat?sidebar=preview');
  const { browserApi: api } = await import('@/api/browser');
  const task = (await api.getConversationRecentTaskPage(null, 1)).tasks[0];
  const locator = [task.projectId, task.taskId, task.latestRun!.runId] as const;
  const row = await api.createServerConnection({ name: '预览服务器', host: 'test.invalid', env: 'test', authMethod: 'password', username: 'demo', port: 22 });
  expect((await api.getConversationRun(...locator)).connections ?? []).not.toContainEqual(expect.objectContaining({ id: row.id }));
  const origin = { projectId: task.projectId, taskId: task.taskId, runId: task.latestRun!.runId };
  const draft = await api.openRemoteTerminal(row.id, { kind: 'draft', projectId: task.projectId });
  expect(draft.status).toBe('Connected');
  await expect(api.bindConversationConnection(...locator, row.id)).rejects.toMatchObject({ code: 'terminal.session-not-found' });
  const scoped = await api.openRemoteTerminal(row.id, { kind: 'run', origin });
  expect(scoped.sessionId).not.toBe(draft.sessionId);
  await api.bindConversationConnection(...locator, row.id);
  expect((await api.getConversationRun(...locator)).connections).toContainEqual(expect.objectContaining({ id: row.id, name: row.name }));
  await api.unbindConversationConnection(...locator, row.id);
  expect((await api.getConversationRun(...locator)).connections).toEqual([]);
  const { run } = await api.createConversationRun({ projectId: task.projectId, runMode: 'direct', content: 'Test', connectionId: row.id });
  expect(run.connections).toContainEqual(expect.objectContaining({ id: row.id, name: row.name }));
  expect((await api.listTerminalSessions()).find(s => s.sessionId === draft.sessionId)?.origin?.runId).toBe(run.runId);
  await api.closeTerminalSession(draft.sessionId);
  await api.closeTerminalSession(scoped.sessionId);
  await expect(api.bindConversationConnection(...locator, row.id)).rejects.toMatchObject({ code: 'terminal.session-not-found' });
});
