/** @vitest-environment jsdom */
import { act } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type { LocalPendingPageVm, RemoteQueuePreviewVm } from '@/types';
import {
  absent, byId, click, deferred, group, locator, other, page, press, reads, readyPreview, renderPage,
  respond, scope, select, submission, unmountPage,
} from './remote-task-board-fixture';

const preview = reads.previewRemoteQueuedTask;
const pending = reads.listLocalPendingSubmissions;
const execute = () => click(byId('remote-execute-two'));
const refresh = () => act(async () => reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0]());

describe('queued task execution through conversation home', () => {
  beforeEach(() => { preview.mockResolvedValue(readyPreview); });

  it('hands off the selected task and untouched source to the composer without claiming or loading configuration', async () => {
    const detail = { ...readyPreview, content: '  original\n', handoff: 'Only test refunds' };
    preview.mockResolvedValue(detail);
    const { onExecuteTask } = await renderPage();
    expect(preview).not.toHaveBeenCalled();
    await execute();
    expect(preview).toHaveBeenCalledExactlyOnceWith(locator);
    expect(onExecuteTask).toHaveBeenCalledExactlyOnceWith({ preview: detail, group, task: group.tasks[1] });
    expect(absent('remote-queue-sheet')).toBe(true);
    for (const read of [reads.getConversationWorkspaces, reads.getAgentRegistry, reads.getWorkflowTemplates, reads.startRemoteQueuedTask]) {
      expect(read).not.toHaveBeenCalled();
    }
  });

  it('keeps the same preview and read when a task is renamed or linked to a local run', async () => {
    const task = { ...group.tasks[1], nodeName: '', taskTitle: 'Initial name' };
    const renamed = { ...task, taskTitle: 'Revised name' };
    const linked = { ...renamed, localRun: { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'r' } };
    for (const row of [task, renamed, linked]) {
      reads.getRemoteTaskBoard.mockResolvedValueOnce({ ...page, groups: [{ ...group, tasks: [row] }] });
    }
    const { onExecuteTask } = await renderPage();
    await click(byId('remote-preview-two'));
    const sheet = byId('remote-queue-sheet');
    expect(sheet.textContent).toContain('Initial name');
    await refresh();
    expect(byId('remote-queue-sheet')).toBe(sheet);
    expect(sheet.textContent).toContain('Revised name');
    await refresh();
    expect(byId('remote-queue-sheet')).toBe(sheet);
    expect(preview).toHaveBeenCalledExactlyOnceWith(locator);
    expect(onExecuteTask).not.toHaveBeenCalled();
  });

  it('keeps the execute spinner and hands off the latest row after display-only updates', async () => {
    const request = deferred<RemoteQueuePreviewVm>();
    preview.mockReturnValue(request.promise);
    const { onExecuteTask } = await renderPage();
    await execute();
    const button = byId('remote-execute-two');
    const task = { ...group.tasks[1], nodeName: 'Revised review', localRun: { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'r' } };
    const updated = { ...group, tasks: [task] };
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [updated] });
    await refresh();
    expect(byId('remote-execute-two')).toBe(button);
    expect(button.getAttribute('aria-busy')).toBe('true');
    expect(button.matches(':disabled')).toBe(true);
    await act(async () => request.resolve(readyPreview));
    expect(onExecuteTask).toHaveBeenCalledExactlyOnceWith({ preview: readyPreview, group: updated, task });
    expect(preview).toHaveBeenCalledExactlyOnceWith(locator);
  });

  it('uses a B1 title without inferring execution permission when only the preview knows the task is not a node', async () => {
    const task = { ...group.tasks[1], nodeName: '', taskTitle: 'Verify refund requests' };
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [task] }] });
    preview.mockResolvedValue({ ...readyPreview, execution: 'node' });
    const { onExecuteTask } = await renderPage();
    expect(byId('remote-task-two').querySelector('h3')?.textContent).toBe(task.taskTitle);
    expect(byId('remote-execute-two').matches(':disabled')).toBe(false);
    await execute();
    expect(preview).toHaveBeenCalledExactlyOnceWith(locator);
    expect(byId('remote-queue-sheet').textContent).toContain(task.taskTitle);
    expect(byId('remote-queue-unavailable').textContent).toBe(i18n.t('remote.queue.execution.node'));
    expect(absent('remote-queue-execute')).toBe(true);
    expect(onExecuteTask).not.toHaveBeenCalled();
    expect(reads.startRemoteQueuedTask).not.toHaveBeenCalled();
  });

  it('uses the already loaded preview when choosing execute inside it', async () => {
    const { onExecuteTask } = await renderPage();
    await click(byId('remote-preview-two'));
    expect(byId('remote-queue-execute').textContent).toBe(i18n.t('remote.board.execute'));
    await click(byId('remote-queue-execute'));
    expect(preview).toHaveBeenCalledExactlyOnceWith(locator);
    expect(onExecuteTask).toHaveBeenCalledExactlyOnceWith({ preview: readyPreview, group, task: group.tasks[1] });
    expect(absent('remote-queue-sheet')).toBe(true);
    expect(reads.startRemoteQueuedTask).not.toHaveBeenCalled();
  });

  it.each(['node', 'capability', 'gateway'] as const)('explains %s on the row before any preview read', async reason => {
    const tasks = group.tasks.map(task => ({ ...task, isNodeTask: reason !== 'node' }));
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks }], execution: reason === 'node' ? 'ready' : reason });
    const { onExecuteTask } = await renderPage();
    expect(byId('remote-execute-two').matches(':disabled')).toBe(true);
    expect(byId('remote-task-two').textContent).toContain(i18n.t(`remote.queue.execution.${reason}`));
    await execute();
    expect(preview).not.toHaveBeenCalled();
    await click(byId('remote-preview-two'));
    expect(byId('remote-queue-content').textContent).toContain(readyPreview.content);
    expect(absent('remote-queue-execute')).toBe(true);
    expect(onExecuteTask).not.toHaveBeenCalled();
  });

  it.each(['node', 'capability', 'gateway'] as const)('shows %s from a refused execution preview without fetching the same detail twice', async execution => {
    preview.mockResolvedValue({ ...readyPreview, execution });
    const { onExecuteTask } = await renderPage();
    await execute();
    expect(byId('remote-queue-unavailable').textContent).toBe(i18n.t(`remote.queue.execution.${execution}`));
    expect(preview).toHaveBeenCalledExactlyOnceWith(locator);
    expect(onExecuteTask).not.toHaveBeenCalled();
    expect(absent('remote-queue-execute')).toBe(true);
  });

  it('reconciles the runtime gate and node identity even when a continued board reports no other changes', async () => {
    reads.getRemoteTaskBoard.mockResolvedValueOnce({ ...page, nextCursor: 'more' })
      .mockResolvedValueOnce({ ...page, groups: [] })
      .mockResolvedValueOnce({ ...page, execution: 'capability' })
      .mockResolvedValueOnce({ ...page, execution: 'ready', groups: [{ ...group, tasks: [group.tasks[0], { ...group.tasks[1], isNodeTask: false }] }] });
    await renderPage();
    await click(byId('remote-more-groups'));
    expect(byId('remote-execute-two').matches(':disabled')).toBe(false);
    await refresh();
    expect(byId('remote-execute-two').matches(':disabled')).toBe(true);
    expect(byId('remote-task-two').textContent).toContain(i18n.t('remote.queue.execution.capability'));
    await refresh();
    expect(byId('remote-execute-one').matches(':disabled')).toBe(false);
    expect(byId('remote-execute-two').matches(':disabled')).toBe(true);
    expect(byId('remote-task-two').textContent).toContain(i18n.t('remote.queue.execution.node'));
    expect(preview).not.toHaveBeenCalled();
  });

  it('coalesces repeated clicks and shows progress on that task until navigation', async () => {
    const request = deferred<RemoteQueuePreviewVm>();
    preview.mockReturnValue(request.promise);
    const { onExecuteTask } = await renderPage(true);
    const button = byId('remote-execute-two');
    await act(async () => { button.click(); button.click(); });
    expect(button.matches(':disabled')).toBe(true);
    expect(button.getAttribute('aria-busy')).toBe('true');
    expect(absent('remote-queue-sheet')).toBe(true);
    expect(preview).toHaveBeenCalledExactlyOnceWith(locator);
    await act(async () => request.resolve(readyPreview));
    expect(onExecuteTask).toHaveBeenCalledTimes(1);
    expect(button.matches(':disabled')).toBe(false);
  });

  it('retries a failed execution read without a second automatic read', async () => {
    preview.mockRejectedValueOnce({ code: 'multica.network-failed' });
    const { onExecuteTask } = await renderPage();
    await execute();
    expect(preview).toHaveBeenCalledTimes(1);
    expect(byId('remote-queue-sheet').querySelector('[role="alert"]')?.textContent).toContain(i18n.t('remote.queue.previewFailed'));
    await click([...byId('remote-queue-sheet').querySelectorAll('button')].find(button => button.textContent === i18n.t('common.retry'))!);
    expect(preview.mock.calls).toEqual([[locator], [locator]]);
    expect(onExecuteTask).toHaveBeenCalledTimes(1);
  });

  it.each(['removed', 'running', 'registration', 'workspace', 'filter', 'unmounted'] as const)(
    'does not navigate on a late preview after the target was retired: %s', async reason => {
      const request = deferred<RemoteQueuePreviewVm>();
      preview.mockReturnValue(request.promise);
      const { onExecuteTask } = await renderPage();
      await execute();
      if (reason === 'unmounted') await unmountPage();
      else if (reason === 'workspace') {
        reads.getRemoteTaskBoard.mockResolvedValue({ ...page, workspaceId: other.id });
        await select('remote-board-workspace', other.name);
      } else if (reason === 'filter') await press(byId('remote-filter-queued'), 'Enter');
      else {
        reads.getRemoteTaskBoard.mockResolvedValue(reason === 'registration' ? { ...page, registrationId: 'replacement' }
          : { ...page, groups: reason === 'removed' ? [] : [{ ...group, tasks: [{ ...group.tasks[1], status: 'running' }] }] });
        await refresh();
      }
      await act(async () => request.resolve(readyPreview));
      expect(onExecuteTask).not.toHaveBeenCalled();
      expect(absent('remote-queue-sheet')).toBe(true);
      expect(reads.startRemoteQueuedTask).not.toHaveBeenCalled();
    });

  it.each([
    ['issue', { ...page, groups: [{ ...group, issueId: 'different' }] }],
    ['round', { ...page, groups: [{ ...group, tasks: [{ ...group.tasks[1], round: 3 }] }] }],
    ['node gate', { ...page, groups: [{ ...group, tasks: [{ ...group.tasks[1], isNodeTask: false }] }] }],
    ['runtime gate', { ...page, execution: 'capability' }],
  ] satisfies [string, typeof page][])('retires an execution when its %s changes even with the same remote task ID', async (_, changed) => {
    const request = deferred<RemoteQueuePreviewVm>();
    preview.mockReturnValue(request.promise);
    const { onExecuteTask } = await renderPage();
    await execute();
    reads.getRemoteTaskBoard.mockResolvedValue(changed);
    await refresh();
    expect(byId('remote-execute-two').getAttribute('aria-busy')).toBe('false');
    await act(async () => request.resolve(readyPreview));
    expect(onExecuteTask).not.toHaveBeenCalled();
    expect(absent('remote-queue-sheet')).toBe(true);
  });

  it('drops the old execution intent if a different task is previewed', async () => {
    const stale = deferred<RemoteQueuePreviewVm>();
    preview.mockReturnValueOnce(stale.promise).mockResolvedValueOnce({ ...readyPreview, remoteTaskId: 'one', goal: 'New request' });
    const { onExecuteTask } = await renderPage();
    await execute();
    await click(byId('remote-preview-one'));
    await act(async () => stale.resolve(readyPreview));
    expect(onExecuteTask).not.toHaveBeenCalled();
    expect(byId('remote-queue-sheet').textContent).toContain('New request');
    expect(preview).toHaveBeenCalledTimes(2);
  });

  it('opens the original conversation instead of loading another delivery sheet on the board', async () => {
    pending.mockImplementation(async query => respond(query, query.category === 'attention'
      ? [submission('other', { projectId: 'p', taskId: 't', runId: 'r' })] : []));
    const { onSelectRun } = await renderPage();
    await click(byId('local-pending-open-other'));
    expect(onSelectRun).toHaveBeenCalledExactlyOnceWith('p', 't', 'r');
    expect(reads.reviewLocalDelivery).not.toHaveBeenCalled();
    expect(absent('remote-delivery-sheet')).toBe(true);
  });

  it('keeps existing rows during a failed local refresh and retries only that category', async () => {
    const next = deferred<LocalPendingPageVm>();
    let count = 0;
    pending.mockImplementation(async query => {
      if (query.category !== 'attention') return respond(query, []);
      if (++count === 1) return respond(query, [submission('before')], { nextCursor: 'p1' });
      if (count === 2) return next.promise;
      return respond(query, [submission('after')]);
    });
    await renderPage();
    await refresh();
    expect(byId('local-pending-item-before')).toBeTruthy();
    expect(byId('local-pending-more').matches(':disabled')).toBe(true);
    await act(async () => next.reject({ code: 'multica.network-failed' }));
    expect(byId('local-pending-item-before')).toBeTruthy();
    expect(byId('local-pending').textContent).toContain(i18n.t('remote.pending.loadFailed'));
    const before = pending.mock.calls.length;
    await click(byId('local-pending-refresh-retry'));
    expect(pending.mock.calls.length).toBe(before + 1);
    expect(count).toBe(3);
    expect(byId('local-pending-item-after')).toBeTruthy();
    expect(absent('local-pending-item-before')).toBe(true);
  });

  it('coalesces a refresh burst behind a pending first read and retires stale results', async () => {
    const stale = deferred<LocalPendingPageVm>();
    let attentionCalls = 0;
    pending.mockImplementation(async query => {
      if (query.category !== 'attention') return respond(query, []);
      if (++attentionCalls === 1) return stale.promise;
      return respond(query, [submission('fresh')]);
    });
    await renderPage();
    await refresh();
    await refresh();
    expect(attentionCalls).toBe(1);
    await act(async () => stale.resolve(respond({ ...scope, category: 'attention', cursor: null }, [submission('stale')])));
    expect(attentionCalls).toBe(2);
    expect(absent('local-pending-item-stale')).toBe(true);
    expect(byId('local-pending-item-fresh')).toBeTruthy();
  });
});
