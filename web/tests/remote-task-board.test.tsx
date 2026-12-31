/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { browserApi } from '@/api/browser';
import i18n from '@/i18n';
import type { RemoteTaskBoardPageVm, RemoteTaskBoardQuery } from '@/types';
import { absent, byId, click, deferred, group, localTask, other, page, press, reads, renderPage, respond, scope, select, submission, typeInto, unavailable } from './remote-task-board-fixture';

const firstQuery: RemoteTaskBoardQuery = { ...scope, filter: 'all', search: '', projectId: null, issueId: null, cursor: null };
const board = reads.getRemoteTaskBoard;
const latest = () => board.mock.calls.at(-1)![0];

describe('task board', () => {
  const localRun = { projectId: 'project', taskId: 'original', runId: 'accepted', taskUuid: 'original-uuid' };

  it('opens an accepted task directly from its keyboard-accessible row without reading history or matching names', async () => {
    const task = { ...group.tasks[0], status: 'completed' };
    board.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [{ ...task, localRun }, { ...task, remoteTaskId: 'other' }] }] });
    const { onSelectRun } = await renderPage();
    const open = byId('remote-open-one');
    expect(open).toBeInstanceOf(HTMLButtonElement);
    expect(open.tabIndex).toBe(0);
    expect(open.className).not.toContain('after:inset-0');
    expect(byId('remote-task-one').className).not.toContain('hover:');
    await click(byId('remote-task-one'));
    expect(onSelectRun).not.toHaveBeenCalled();
    expect(open.textContent).toContain(i18n.t('remote.board.openRun'));
    await click(open);
    expect(onSelectRun).toHaveBeenCalledExactlyOnceWith('project', 'original', 'accepted', 'original-uuid');
    expect(absent('remote-open-other')).toBe(true);
    board.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [task] }] });
    await act(async () => reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0]());
    expect(absent('remote-open-one')).toBe(true);
    expect(reads.getRemoteExecutionHistory).not.toHaveBeenCalled();
  });

  it('keeps the exact board locator when manually loaded history points to another run before and after refresh', async () => {
    const task = { ...group.tasks[0], status: 'completed', localRun };
    board.mockImplementation(async () => structuredClone({ ...page, groups: [{ ...group, tasks: [task] }] }));
    const history = { ...localTask, id: task.remoteTaskId, status: 'completed', runId: 'other' };
    reads.getRemoteExecutionHistory.mockResolvedValueOnce({ ...scope, syncComplete: true, tasks: [history] })
      .mockResolvedValue({ ...scope, syncComplete: true, tasks: [{ ...history, runId: 'another' }] });
    const { onSelectRun } = await renderPage();
    await click(byId('remote-local-history'));
    await click(byId('remote-open-one'));
    await act(async () => reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0]());
    await click(byId('remote-open-one'));
    expect(reads.getRemoteExecutionHistory).toHaveBeenCalledTimes(2);
    const exact = ['project', 'original', 'accepted', 'original-uuid'];
    expect(onSelectRun.mock.calls).toEqual([exact, exact]);
  });

  it('keeps preview and pending controls independent of the exact row locator', async () => {
    board.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [{ ...group.tasks[0], localRun }] }] });
    reads.getRemoteExecutionSummary.mockResolvedValue({ ...scope, syncComplete: true, tasks: [{ ...localTask, id: 'one' }] });
    reads.listLocalPendingSubmissions.mockImplementation(async q => respond(q, q.category === 'attention' ? [submission('one')] : []));
    reads.previewRemoteQueuedTask.mockRejectedValue(unavailable);
    const { onSelectRun } = await renderPage();
    expect(byId('remote-task-one').querySelector('button button')).toBeNull();
    await click(byId('local-pending-acknowledge-one'));
    expect(reads.acknowledgeLocalDelivery).toHaveBeenCalledTimes(1);
    await click(byId('remote-preview-one'));
    expect(reads.previewRemoteQueuedTask).toHaveBeenCalledTimes(1);
    expect(onSelectRun).not.toHaveBeenCalled();
    await press(byId('remote-queue-sheet'), 'Escape');
    await click(byId('remote-open-one'));
    expect(onSelectRun).toHaveBeenCalledExactlyOnceWith('project', 'original', 'accepted', 'original-uuid');
  });

  it('uses real titles and safe fallbacks in rows and preview, without enabling non-node execution', async () => {
    const plain = { ...group.tasks[0], isNodeTask: false, nodeName: '', round: 0 };
    const tasks = [{ ...plain, taskTitle: 'Audit invoices' }, { ...plain, remoteTaskId: 'opaque-id', taskTitle: '  ' },
      { ...plain, remoteTaskId: 'node-id', isNodeTask: true }];
    board.mockResolvedValue({ ...page, groups: [{ ...group, tasks }, { ...group, issueTitle: 'opaque-issue', issueId: 'opaque-issue', issueKey: null,
      tasks: [{ ...plain, remoteTaskId: 'no-name' }] }] });
    reads.previewRemoteQueuedTask.mockImplementation(async locator => ({ ...locator, goal: 'Goal', content: 'Body', materials: [],
      outputFields: [], handoff: null, execution: 'ready' }));
    await renderPage();
    expect(byId('remote-task-one').textContent).toContain('Audit invoices');
    expect(byId('remote-task-opaque-id').textContent).toContain(group.issueTitle);
    expect(byId('remote-task-opaque-id').textContent).not.toContain('opaque-id');
    expect(byId('remote-task-node-id').textContent).toContain(i18n.t('workflowEditor.unnamedNode'));
    expect(byId('remote-task-no-name').textContent).toContain(i18n.t('remote.board.plainTask'));
    expect(byId('remote-group-opaque-issue').textContent).not.toContain('opaque-issue');
    expect(byId('remote-execute-one').matches(':disabled')).toBe(true);
    await click(byId('remote-preview-one'));
    expect(byId('remote-queue-sheet').textContent).toContain('Audit invoices');
    expect(absent('remote-queue-execute')).toBe(true);
  });

  it('groups automatic execution immediately before local history on the tabs row even when history hides', async () => {
    await renderPage();
    const auto = byId('remote-auto-settings');
    expect(byId('remote-board-toolbar').contains(auto)).toBe(false);
    expect(auto.nextElementSibling).toBe(byId('remote-local-history'));
    expect(auto.querySelector('svg')).not.toBeNull();
    await press(byId('remote-filter-queued'), 'Enter');
    expect(absent('remote-local-history')).toBe(true);
    expect(byId('remote-auto-settings').parentElement?.className).toContain('ml-auto');
  });

  it('shows one group for a requirement in review and enables preview and execution only on its queued rows', async () => {
    const tasks = [...group.tasks, ...['running', 'completed', 'unexpected'].map(status => ({
      ...group.tasks[1], remoteTaskId: status, status,
    }))];
    board.mockResolvedValue({ ...page, groups: [{ ...group, tasks }] });
    reads.getRemoteExecutionSummary.mockResolvedValue({ ...scope, syncComplete: true, tasks: [{ ...localTask, id: 'unexpected' }] });
    const { host } = await renderPage();
    const section = byId('remote-group-issue');
    expect(host.querySelectorAll('[data-testid^="remote-group-"]')).toHaveLength(1);
    for (const text of ['GB-7', 'Refunds', 'Billing', 'December']) expect(section.textContent).toContain(text);
    expect(section.querySelectorAll('[data-testid^="remote-task-"]')).toHaveLength(tasks.length);
    const row = byId('remote-task-two');
    expect(row.textContent).toContain('待执行');
    const heading = row.querySelector('h3')!;
    expect(heading.textContent).toBe('Review');
    const metadata = heading.parentElement!.nextElementSibling!;
    for (const text of ['Reviewer', i18n.t('remote.queue.round', { round: 2 })]) expect(metadata.textContent).toContain(text);
    expect(row.parentElement?.className).toContain('divide-y');
    expect(row.className).toContain('@2xl:grid-cols-subgrid');
    const controls = byId('remote-preview-two').parentElement!;
    expect(controls.contains(byId('remote-execute-two'))).toBe(true);
    expect(controls.className).toContain('col-span-full');
    expect(controls.className).toContain('flex-wrap');
    const unknown = byId('remote-task-unexpected');
    expect(unknown.textContent).toContain(i18n.t('remote.board.status.unknown'));
    expect(unknown.querySelector('[data-testid^="remote-open-"], [data-testid^="remote-preview-"]')).toBeNull();
    expect([...section.querySelectorAll('[data-testid^="remote-preview-"]')].map(el => el.getAttribute('data-testid')))
      .toEqual(['remote-preview-one', 'remote-preview-two']);
    expect([...section.querySelectorAll('[data-testid^="remote-execute-"]')].map(el => el.getAttribute('data-testid')))
      .toEqual(['remote-execute-one', 'remote-execute-two']);
    expect(host.querySelector('[data-testid="remote-queue-open"]')).toBeNull();
    expect(board).toHaveBeenCalledExactlyOnceWith(firstQuery);
    expect(reads.previewRemoteQueuedTask).not.toHaveBeenCalled();
    expect(reads.getConversationWorkspaces).not.toHaveBeenCalled();
    expect(reads.getRemoteExecutionHistory).not.toHaveBeenCalled();
  });

  it('keeps manual and attention rows, then opens the exact pending run only on user request', async () => {
    const auto = { ...group.tasks[0], autoExecute: true };
    const active = { ...auto, status: 'running' };
    board.mockResolvedValue({ ...page, groups: [{ ...group, autoExecutable: true, tasks: [
      auto, group.tasks[1], { ...active, remoteTaskId: 'unattended' }, { ...active, remoteTaskId: 'paused', needsAttention: true },
      { ...active, remoteTaskId: 'awaiting' },
    ] }, { ...group, issueId: 'disabled', tasks: [{ ...auto, remoteTaskId: 'manual' }] }] });
    reads.getRemoteExecutionSummary.mockResolvedValue({ ...scope, syncComplete: true, tasks: [
      { ...localTask, id: 'awaiting' }, { ...localTask, id: 'paused' }, { ...localTask, id: 'unrelated' },
    ] });
    reads.listLocalPendingSubmissions.mockImplementation(async q => respond(q, q.category === 'attention' ? [
      submission('awaiting', { projectId: 'original', taskId: 'task-id', runId: 'run-id' }), submission('off-page'),
    ] : []));
    const { onSelectRun, onExecuteTask } = await renderPage();
    expect(absent('remote-task-one')).toBe(false);
    await press(byId('remote-filter-queued'), 'Enter');
    expect(latest().filter).toBe('queued');
    for (const id of ['remote-task-one', 'remote-task-unattended', 'remote-local-unrelated']) expect(absent(id)).toBe(true);
    for (const id of ['remote-task-two', 'remote-task-manual', 'remote-task-paused', 'local-pending-item-awaiting', 'local-pending-item-off-page']) expect(absent(id)).toBe(false);
    expect(onSelectRun).not.toHaveBeenCalled();
    expect(onExecuteTask).not.toHaveBeenCalled();
    await click(byId('remote-open-paused'));
    expect(onSelectRun).toHaveBeenLastCalledWith(localTask.projectId, localTask.localTaskId, localTask.runId);
    await click(byId('remote-open-awaiting'));
    expect(onSelectRun).toHaveBeenLastCalledWith('original', 'task-id', 'run-id');
    expect(reads.reviewLocalDelivery).not.toHaveBeenCalled();
    expect(reads.previewRemoteQueuedTask).not.toHaveBeenCalled();
    await typeInto(byId('task-search-input'), 'GB-7');
    await press(byId('task-search-input'), 'Enter');
    expect(absent('local-pending-item-off-page')).toBe(true);
    expect(absent('local-pending-item-awaiting')).toBe(false);
  });

  it('uses the remote project and release plan instead of local names for pending membership', async () => {
    reads.getRemoteTaskOptions.mockImplementation(async query => ({ ...query, registrationId: page.registrationId, nextCursor: null,
      items: query.projectId ? [{ id: '-7', name: 'Winter' }] : [{ id: 'cloud:p1', name: 'Billing' }] }));
    reads.listLocalPendingSubmissions.mockImplementation(async q => respond(q, q.category === 'draft' ? [
      submission('one', { state: 'none' }), submission('outside', { state: 'none' }),
    ] : []));
    board.mockImplementation(async q => ({ ...page, groups: q.planId === '-7' ? [] : [group] }));
    await renderPage();
    await press(byId('remote-filter-queued'), 'Enter');
    await select('remote-board-project', 'Billing');
    expect(absent('local-pending-item-outside')).toBe(true);
    expect(absent('local-pending-item-one')).toBe(false);
    await select('remote-board-plan', 'Winter');
    expect(latest()).toMatchObject({ projectId: 'cloud:p1', planId: '-7', filter: 'queued' });
    expect(absent('local-pending-item-one')).toBe(true);
  });

  it('shows the workspace name of a custom status and translates builtin ones', async () => {
    board.mockResolvedValue({ ...page, groups: [
      { ...group, issueId: 'custom', issueStatus: 'in_progress', issueStatusName: '开发中' },
      { ...group, issueId: 'builtin', issueStatus: 'blocked' },
    ] });
    await renderPage();
    expect(byId('remote-group-custom').textContent).toContain('开发中');
    expect(byId('remote-group-builtin').textContent).toContain(i18n.t('remote.taskManagement.issueStatus.blocked'));
  });

  it('reuses a pending all query after switching all → queued → all on the same board', async () => {
    const pending = deferred<RemoteTaskBoardPageVm>();
    board.mockReturnValueOnce(pending.promise).mockResolvedValueOnce({ ...page, groups: [] });
    const { host } = await renderPage();
    await press(byId('remote-filter-queued'), 'Enter');
    await press(byId('remote-filter-all'), 'Enter');
    expect(board.mock.calls.map(([query]) => query.filter)).toEqual(['all', 'queued']);
    await act(async () => pending.resolve(page));
    expect(host.textContent).toContain(group.issueTitle);
    expect(board).toHaveBeenCalledTimes(2);
  });

  it('queries each task tab at the source and submits only the current search, ignoring a late result', async () => {
    vi.useFakeTimers();
    const { host } = await renderPage();
    expect(byId('remote-filter-all').getAttribute('aria-selected')).toBe('true');
    for (const filter of ['queued', 'running', 'finished'] as const) {
      await press(byId(`remote-filter-${filter}`), 'Enter');
      expect(latest()).toEqual({ ...firstQuery, filter });
    }
    const input = byId('task-search-input');
    const old = deferred<RemoteTaskBoardPageVm>();
    board.mockReturnValueOnce(old.promise).mockResolvedValueOnce({ ...page, groups: [] });
    await typeInto(input, 'G');
    await typeInto(input, 'GB');
    expect(board).toHaveBeenCalledTimes(4);
    await act(async () => vi.advanceTimersByTimeAsync(300));
    expect(latest()).toEqual({ ...firstQuery, filter: 'finished', search: 'GB' });
    await typeInto(input, 'GB-40');
    await press(input, 'Enter');
    expect(latest()).toEqual({ ...firstQuery, filter: 'finished', search: 'GB-40' });
    await act(async () => old.resolve(page));
    await act(async () => vi.advanceTimersByTimeAsync(300));
    expect(board).toHaveBeenCalledTimes(6);
    expect(host.textContent).toContain(i18n.t('remote.board.empty'));
    expect(host.textContent).not.toContain(group.issueTitle);
  });

  it('reads plans only for a selected remote project and distinguishes a signed ID from null and omission', async () => {
    const projectId = 'cloud:p1';
    const planId = '-9007199254740993';
    const options = { ...scope, registrationId: page.registrationId, nextCursor: null };
    reads.getRemoteTaskOptions.mockResolvedValueOnce({ ...options, projectId: null, items: [
      { id: projectId, name: 'Cloud billing' }, { id: 'cloud:p2', name: 'Cloud shipping' },
    ] }).mockResolvedValueOnce({ ...options, projectId, items: [{ id: planId, name: 'Winter' }] });
    await renderPage();
    expect(reads.getRemoteTaskOptions).toHaveBeenCalledExactlyOnceWith({ ...scope, projectId: null, cursor: null });
    await select('remote-board-project', 'Cloud billing');
    expect(reads.getRemoteTaskOptions).toHaveBeenLastCalledWith(expect.objectContaining({ ...scope, projectId, cursor: null }));
    await select('remote-board-plan', 'Winter');
    expect(latest()).toMatchObject({ projectId, planId });
    await select('remote-board-plan', i18n.t('remote.board.unscheduled'));
    expect(latest()).toMatchObject({ projectId, planId: null });
    await select('remote-board-project', 'Cloud shipping');
    expect(latest().projectId).toBe('cloud:p2');
    expect(latest()).not.toHaveProperty('planId');
    await typeInto(byId('task-search-input'), 'GB-7');
    await press(byId('task-search-input'), 'Enter');
    board.mockResolvedValue({ ...page, workspaceId: other.id, groups: [] });
    await select('remote-board-workspace', other.name);
    expect(latest()).toStrictEqual({ ...firstQuery, workspaceId: other.id });
    expect((byId('task-search-input') as HTMLInputElement).value).toBe('');
  });

  it('continues both layers independently, retrying only the failed group with its original cursor', async () => {
    const taskCursor = 'task/+==', groupCursor = 'group/+==';
    const nextTask = { ...group.tasks[0], remoteTaskId: 'third', round: 3 };
    const nextGroup = { ...group, issueId: 'another', issueKey: 'GB-8', tasks: [{ ...nextTask, remoteTaskId: 'fourth' }] };
    const pending = deferred<RemoteTaskBoardPageVm>();
    board.mockResolvedValueOnce({ ...page, nextCursor: groupCursor, groups: [{ ...group, nextCursor: taskCursor }] })
      .mockReturnValueOnce(pending.promise)
      .mockResolvedValueOnce({ ...page, groups: [{ ...group, tasks: [nextTask] }] })
      .mockResolvedValueOnce({ ...page, groups: [nextGroup] });
    const { host } = await renderPage();
    const anchor = byId('remote-task-one');
    const more = byId('remote-more-tasks-issue');
    await act(async () => { more.click(); more.click(); });
    expect(board).toHaveBeenCalledTimes(2);
    const continuation = { ...firstQuery, registrationId: page.registrationId, cursor: taskCursor, issueId: group.issueId };
    expect(latest()).toEqual(continuation);
    await act(async () => pending.reject({ code: 'multica.network-failed', params: {} }));
    expect(byId('remote-task-one')).toBe(anchor);
    await click(byId('remote-retry-tasks-issue'));
    expect(latest()).toEqual(continuation);
    expect(byId('remote-group-issue').contains(byId('remote-task-third'))).toBe(true);
    await click(byId('remote-more-groups'));
    expect(latest()).toEqual({ ...firstQuery, registrationId: page.registrationId, cursor: groupCursor });
    expect(byId('remote-group-another').contains(byId('remote-task-fourth'))).toBe(true);
    expect(byId('remote-task-one')).toBe(anchor);
    expect(host.querySelectorAll('[data-testid^="remote-task-"]')).toHaveLength(4);
    expect(host.querySelector('[data-testid^="remote-more-"]')).toBeNull();
    expect(reads.previewRemoteQueuedTask).not.toHaveBeenCalled();
  });

  it('does not splice a continuation from a replacement registration of the same runtime', async () => {
    board.mockResolvedValueOnce({ ...page, nextCursor: 'next' }).mockResolvedValueOnce({
      ...page, registrationId: 'replacement', groups: [{ ...group, issueId: 'other', issueTitle: 'Wrong registration' }],
    });
    const { host } = await renderPage();
    await click(byId('remote-more-groups'));
    expect(board.mock.calls[1][0]).toMatchObject({ cursor: 'next', registrationId: page.registrationId });
    expect(host.textContent).not.toContain('Wrong registration');
  });

  it('separates unavailable, loading and empty results and can retry without leaving the board', async () => {
    const initial = deferred<RemoteTaskBoardPageVm>();
    board.mockReturnValueOnce(initial.promise).mockResolvedValueOnce({ ...page, groups: [] });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.board.loading'));
    expect(host.textContent).not.toContain(i18n.t('remote.board.empty'));
    await act(async () => initial.reject(unavailable));
    expect(host.textContent).toContain(i18n.t('remote.board.unavailable'));
    expect(host.textContent).not.toContain(i18n.t('remote.board.empty'));
    await click(byId('remote-board-retry'));
    expect(host.textContent).toContain(i18n.t('remote.board.empty'));
    expect(board).toHaveBeenCalledTimes(2);
  });

  it('never falls back to demo data or empty success when the browser has no trusted read source', async () => {
    await expect(browserApi.getRemoteTaskBoard(firstQuery)).rejects.toEqual(unavailable);
    await expect(browserApi.getRemoteTaskOptions({ ...scope, projectId: null, cursor: null })).rejects.toEqual(unavailable);
    await expect(browserApi.previewRemoteQueuedTask({
      ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId: 'one',
    })).rejects.toEqual(unavailable);
  });
});
