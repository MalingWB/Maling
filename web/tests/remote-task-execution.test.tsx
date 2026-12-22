/** @vitest-environment jsdom */
import { act } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type {
  ConversationWorkspaceVm, LocalPendingPageVm, LocalPendingQuery, RemoteQueuePreviewVm, StartRemoteTaskVm,
} from '@/types';
import {
  byId, click, deferred, group, page, press, reads, renderPage, scope, select, typeInto,
} from './remote-task-board-fixture';

const preview = reads.previewRemoteQueuedTask;
const start = reads.startRemoteQueuedTask;
const projects = reads.getConversationWorkspaces;
const pending = reads.listLocalPendingSubmissions;

type SubmissionItem = Extract<LocalPendingPageVm['items'][number], { kind: 'submission' }>;

function pendingPage(query: LocalPendingQuery, items: SubmissionItem[], nextCursor: string | null = null): LocalPendingPageVm {
  return {
    workspaceId: query.workspaceId, bindingGeneration: query.bindingGeneration, runtimeId: page.runtimeId,
    registrationId: query.registrationId ?? page.registrationId, category: query.category,
    items, nextCursor,
  };
}

function pendingItem(remoteTaskId: string): SubmissionItem {
  return {
    kind: 'submission', remoteTaskId, operationId: '00000000-0000-4000-8000-000000000002', updatedAt: 1, revision: 2,
    mode: 'automatic', state: 'accepted', step: 'conclusion',
  };
}
const locator = { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId: 'two' };
const project: ConversationWorkspaceVm = { projectId: 'local-project', name: 'Repo', workspacePath: '' };
const readyPreview: RemoteQueuePreviewVm = {
  ...locator, goal: 'Check refunds', materials: ['API notes'], requirements: ['Cover retries'], feedback: null,
  content: 'task prompt body', canExecute: true,
};
const sheet = () => byId('remote-queue-sheet');
const open = () => click(byId('remote-prepare-two'));

function started(overrides: Partial<StartRemoteTaskVm> = {}): StartRemoteTaskVm {
  return {
    remoteTaskId: 'two', runId: 'run-1', runStatus: 'running', runOutcome: null,
    delivery: { revision: 1, conclusion: null, missingResult: false, manualOnly: false, editGeneration: 0, submission: null },
    ...overrides,
  };
}

const accepted = started({
  runStatus: 'completed', runOutcome: 'success',
  delivery: {
    revision: 1, conclusion: 'pass', missingResult: false, manualOnly: false, editGeneration: 0,
    submission: { revision: 1, mode: 'automatic', state: 'accepted', step: 'conclusion' },
  },
});

async function fillDirect(supplement = '') {
  await open();
  await act(async () => {});
  await select('remote-queue-project', project.name);
  await select('remote-queue-agent', 'Agent A');
  if (supplement) await typeInto(byId('remote-queue-supplement'), supplement);
}

describe('queued task execution preparation', () => {
  beforeEach(() => {
    projects.mockResolvedValue([project]);
    preview.mockResolvedValue(readyPreview);
  });

  it('shows the task content and keeps start disabled when the local gateway is unavailable', async () => {
    preview.mockResolvedValue({ ...readyPreview, canExecute: false });
    await renderPage();
    await open();
    expect(byId('remote-queue-content').textContent).toContain('task prompt body');
    expect(sheet().textContent).toContain(i18n.t('remote.queue.executionUnavailable'));
    expect(byId('remote-queue-start').matches(':disabled')).toBe(true);
    await click(byId('remote-queue-start'));
    expect(start).not.toHaveBeenCalled();
  });

  it('starts a direct task from the drawer and refreshes the board and local pending', async () => {
    start.mockResolvedValue(accepted);
    await renderPage();
    await open();
    await act(async () => {});
    expect(byId('remote-queue-content').textContent).toContain('task prompt body');
    expect(byId('remote-queue-start').matches(':disabled')).toBe(true);
    await select('remote-queue-project', project.name);
    expect(byId('remote-queue-start').matches(':disabled')).toBe(true);
    await select('remote-queue-agent', 'Agent A');
    expect(byId('remote-queue-start').matches(':disabled')).toBe(false);
    await typeInto(byId('remote-queue-supplement'), 'Local supplement');
    const boardCalls = reads.getRemoteTaskBoard.mock.calls.length;
    const pendingCalls = reads.listLocalPendingSubmissions.mock.calls.length;
    await click(byId('remote-queue-start'));
    expect(start).toHaveBeenCalledTimes(1);
    expect(start.mock.calls[0][0]).toEqual({
      locator, projectId: 'local-project', mode: 'direct', content: 'task prompt body',
      supplement: 'Local supplement', agentType: 'agent-a',
    });
    const result = byId('remote-queue-result');
    expect(result.textContent).toContain(i18n.t('remote.queue.resultAccepted'));
    expect(result.textContent).toContain(i18n.t('remote.queue.resultSuccess'));
    expect(reads.getRemoteTaskBoard).toHaveBeenCalledTimes(boardCalls + 1);
    expect(reads.listLocalPendingSubmissions).toHaveBeenCalledTimes(pendingCalls + 1);
  });

  it('loads templates only after switching to Workflow mode and reports an unknown submission', async () => {
    start.mockResolvedValue(started({
      delivery: {
        revision: 1, conclusion: null, missingResult: false, manualOnly: false, editGeneration: 0,
        submission: { revision: 1, mode: 'automatic', state: 'unknown', step: 'upload' },
      },
    }));
    await renderPage();
    await open();
    await act(async () => {});
    expect(reads.getWorkflowTemplates).not.toHaveBeenCalled();
    await select('remote-queue-mode', 'Workflow');
    expect(reads.getWorkflowTemplates).toHaveBeenCalledTimes(1);
    expect(byId('remote-queue-template')).toBeTruthy();
    await select('remote-queue-project', project.name);
    await select('remote-queue-template', 'Tpl One');
    await click(byId('remote-queue-start'));
    expect(start).toHaveBeenCalledTimes(1);
    const request = start.mock.calls[0][0];
    expect(request).toMatchObject({
      locator, projectId: 'local-project', mode: 'workflow', content: 'task prompt body', workflowTemplateId: 'tpl-1',
    });
    expect(request).not.toHaveProperty('agentType');
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultUnknown'));
  });

  it('shows a localized conflict, re-enables start and shows the draft after retrying', async () => {
    start.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} }).mockResolvedValueOnce(started({
      runStatus: 'completed', runOutcome: 'success',
      delivery: { revision: 2, conclusion: 'pass', missingResult: false, manualOnly: false, editGeneration: 1, submission: null },
    }));
    await renderPage();
    await fillDirect('Retry me');
    await click(byId('remote-queue-start'));
    expect(start).toHaveBeenCalledTimes(1);
    const failure = byId('remote-queue-error').textContent ?? '';
    expect(failure).toContain(i18n.t('remote.queue.startFailed'));
    expect(failure).toContain(i18n.t('errors.delivery.conflict'));
    expect(byId('remote-queue-start').matches(':disabled')).toBe(false);
    expect(document.querySelector('[data-testid="remote-queue-result"]')).toBeNull();
    await click(byId('remote-queue-start'));
    expect(start).toHaveBeenCalledTimes(2);
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultDraft'));
    expect(document.querySelector('[data-testid="remote-queue-error"]')).toBeNull();
  });

  it.each<[string, StartRemoteTaskVm, string]>([
    ['missing result', started({ runStatus: 'completed', runOutcome: 'success', delivery: {
      revision: 1, conclusion: null, missingResult: true, manualOnly: false, editGeneration: 0, submission: null,
    } }), 'remote.queue.resultMissing'],
    ['no draft', started({ runStatus: 'completed', runOutcome: 'success', delivery: null }), 'remote.queue.resultNoDraft'],
    ['failed outcome', started({ runStatus: 'completed', runOutcome: 'failure' }), 'remote.queue.resultFailure'],
  ])('maps %s to its result status', async (_name, result, key) => {
    start.mockResolvedValue(result);
    await renderPage();
    await fillDirect();
    await click(byId('remote-queue-start'));
    expect(byId('remote-queue-result').textContent).toContain(i18n.t(key));
  });

  it('disables repeated starts while a start is in flight and shows the result after it resolves', async () => {
    const pending = deferred<StartRemoteTaskVm>();
    start.mockReturnValueOnce(pending.promise);
    await renderPage();
    await fillDirect('Wait');
    await click(byId('remote-queue-start'));
    expect(start).toHaveBeenCalledTimes(1);
    const button = byId('remote-queue-start');
    expect(button.matches(':disabled')).toBe(true);
    expect(button.textContent).toContain(i18n.t('remote.queue.starting'));
    await click(button);
    expect(start).toHaveBeenCalledTimes(1);
    await act(async () => pending.resolve(accepted));
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultAccepted'));
    expect(byId('remote-queue-start').textContent).not.toContain(i18n.t('remote.queue.starting'));
  });

  it('keeps the sheet in flight and shows the result after a board refresh removes the queued row', async () => {
    const pending = deferred<StartRemoteTaskVm>();
    start.mockReturnValueOnce(pending.promise);
    const refreshed = { ...page, groups: [{ ...group, tasks: group.tasks.filter(task => task.remoteTaskId !== 'two') }] };
    let boardRefreshed = false;
    reads.getRemoteTaskBoard.mockImplementation(async () => (boardRefreshed ? refreshed : page));
    await renderPage();
    await fillDirect('Keep me');
    const listener = reads.subscribeRemoteTaskUpdates.mock.calls[0][0];
    await click(byId('remote-queue-start'));
    boardRefreshed = true;
    await act(async () => {
      listener(undefined, undefined);
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(document.querySelector('[data-testid="remote-task-two"]')).toBeNull();
    expect(byId('remote-queue-start').textContent).toContain(i18n.t('remote.queue.starting'));
    await act(async () => pending.resolve(accepted));
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultAccepted'));
  });

  it('keeps pending rows visible during the post-start refresh and recovers after a failed refresh', async () => {
    start.mockResolvedValue(accepted);
    const refresh = deferred<LocalPendingPageVm>();
    let verifyCalls = 0;
    pending.mockImplementation(async query => {
      if (query.category !== 'verify') return pendingPage(query, []);
      verifyCalls += 1;
      if (verifyCalls === 1) return pendingPage(query, [pendingItem('before')], 'p1');
      if (verifyCalls === 2) return refresh.promise;
      return pendingPage(query, [pendingItem('after')]);
    });
    await renderPage();
    expect(byId('local-pending-item-before')).toBeTruthy();
    await fillDirect();
    await click(byId('remote-queue-start'));
    expect(verifyCalls).toBe(2);
    expect(byId('local-pending-item-before')).toBeTruthy();
    expect(byId('local-pending').textContent).not.toContain(i18n.t('remote.pending.loading'));
    expect(byId('local-pending-more').matches(':disabled')).toBe(true);
    await click(byId('local-pending-more'));
    expect(verifyCalls).toBe(2);
    expect(reads.getRemoteExecutionSummary.mock.calls.length).toBeGreaterThan(1);
    await act(async () => {
      refresh.reject({ code: 'multica.network-failed', params: {} });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(byId('local-pending-item-before')).toBeTruthy();
    expect(byId('local-pending').textContent).toContain(i18n.t('remote.pending.loadFailed'));
    await click(byId('local-pending-refresh-retry'));
    expect(verifyCalls).toBe(3);
    expect(byId('local-pending-item-after')).toBeTruthy();
    expect(document.querySelector('[data-testid="local-pending-item-before"]')).toBeNull();
    expect(document.querySelector('[data-testid="local-pending-refresh-retry"]')).toBeNull();
  });

  it('reissues an in-flight loading tab after start and drops stale caches from other tabs', async () => {
    start.mockResolvedValue(accepted);
    const stale = deferred<LocalPendingPageVm>();
    let verifyCalls = 0;
    let reviseCalls = 0;
    pending.mockImplementation(async query => {
      if (query.category === 'revise') {
        reviseCalls += 1;
        return pendingPage(query, [pendingItem(`revise-${reviseCalls}`)]);
      }
      verifyCalls += 1;
      if (verifyCalls === 1) return stale.promise;
      return pendingPage(query, [pendingItem('fresh')]);
    });
    await renderPage();
    expect(verifyCalls).toBe(1);
    await press(byId('local-pending-tab-revise'), 'Enter');
    expect(reviseCalls).toBe(1);
    expect(byId('local-pending-item-revise-1')).toBeTruthy();
    await press(byId('local-pending-tab-verify'), 'Enter');
    await fillDirect();
    await click(byId('remote-queue-start'));
    expect(verifyCalls).toBe(2);
    expect(byId('local-pending-item-fresh')).toBeTruthy();
    await act(async () => {
      stale.resolve(pendingPage({ ...scope, category: 'verify', cursor: null, workspaceId: scope.workspaceId,
        bindingGeneration: scope.bindingGeneration }, [pendingItem('stale')]));
      await Promise.resolve();
    });
    expect(document.querySelector('[data-testid="local-pending-item-stale"]')).toBeNull();
    expect(byId('local-pending-item-fresh')).toBeTruthy();
    await press(byId('local-pending-tab-revise'), 'Enter');
    expect(reviseCalls).toBe(2);
    expect(byId('local-pending-item-revise-2')).toBeTruthy();
  });
});
