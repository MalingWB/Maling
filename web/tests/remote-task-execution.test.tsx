/** @vitest-environment jsdom */
import { act } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type { LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery, StartRemoteTaskVm } from '@/types';
import {
  byId, click, contains, deferred, fillDirect, group, locator, outcome, page, press, project, reads, readyPreview, renderPage,
  respond, scope, select, started, startTask, submission, typeInto,
} from './remote-task-board-fixture';

const preview = reads.previewRemoteQueuedTask;
const start = reads.startRemoteQueuedTask;
const pending = reads.listLocalPendingSubmissions;
const sheet = () => byId('remote-queue-sheet');
/** The delivery entries the result area offers, in order. */
const entries = () => [...byId('remote-queue-result').querySelectorAll('button')].map(button => button.dataset.testid);
const accepted = started({ runStatus: 'completed', runOutcome: 'success', delivery: outcome({ conclusion: 'pass', submission: { state: 'accepted' } }) });
const pendingPage = (query: LocalPendingQuery, items: LocalPendingItemVm[], nextCursor: string | null = null): LocalPendingPageVm =>
  respond(query, items, { nextCursor });
const pendingItem = (remoteTaskId: string): LocalPendingItemVm => submission(remoteTaskId);

describe('queued task execution preparation', () => {
  beforeEach(() => {
    reads.getConversationWorkspaces.mockResolvedValue([project]);
    preview.mockResolvedValue(readyPreview);
  });

  it('shows the task content and keeps start disabled when the local gateway is unavailable', async () => {
    preview.mockResolvedValue({ ...readyPreview, canExecute: false });
    await renderPage();
    await fillDirect();
    expect(byId('remote-queue-content').textContent).toContain('task prompt body');
    expect(sheet().textContent).toContain(i18n.t('remote.queue.executionUnavailable'));
    expect(byId('remote-queue-start').matches(':disabled')).toBe(true);
    await click(byId('remote-queue-start'));
    expect(start).not.toHaveBeenCalled();
  });

  it('starts a direct task from the drawer and refreshes the board and local pending', async () => {
    start.mockResolvedValue(accepted);
    await renderPage();
    await click(byId('remote-prepare-two'));
    await act(async () => {});
    expect(byId('remote-queue-content').textContent).toContain('task prompt body');
    expect(byId('remote-queue-start').matches(':disabled')).toBe(true);
    await select('remote-queue-project', project.name);
    expect(byId('remote-queue-start').matches(':disabled')).toBe(true);
    await select('remote-queue-agent', 'Agent A');
    expect(byId('remote-queue-start').matches(':disabled')).toBe(false);
    await typeInto(byId('remote-queue-supplement'), 'Local supplement');
    const boardCalls = reads.getRemoteTaskBoard.mock.calls.length;
    const pendingCalls = pending.mock.calls.length;
    await click(byId('remote-queue-start'));
    expect(start).toHaveBeenCalledTimes(1);
    expect(start.mock.calls[0][0]).toEqual({
      locator, projectId: 'local-project', mode: 'direct', content: 'task prompt body',
      supplement: 'Local supplement', agentType: 'agent-a',
    });
    // An accepted delivery has nothing left to open from the result.
    contains(byId('remote-queue-result').textContent, [i18n.t('remote.queue.resultAccepted'), i18n.t('remote.queue.resultSuccess')]);
    expect(entries()).toEqual([]);
    expect(reads.getRemoteTaskBoard).toHaveBeenCalledTimes(boardCalls + 1);
    expect(pending).toHaveBeenCalledTimes(pendingCalls + 1);
  });

  it('loads templates only after switching to Workflow mode and reports an unknown submission with its stop', async () => {
    start.mockResolvedValue(started({
      runStatus: 'completed', runOutcome: 'success',
      delivery: outcome({ conclusion: 'fail', submission: {
        state: 'unknown', step: 'upload', field: 'report', detail: { code: 'delivery.upload_unknown', field: 'report' },
      } }),
    }));
    await renderPage();
    await click(byId('remote-prepare-two'));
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
    contains(byId('remote-queue-result').textContent, [i18n.t('remote.queue.resultUnknown'),
      i18n.t('errors.delivery.upload_unknown', { field: 'report' })]);
    // Both entries stay: the draft can still be changed or reviewed before a retry.
    expect(entries()).toEqual(['remote-result-edit', 'remote-result-review-submit']);
  });

  it('shows a localized conflict, re-enables start and shows the draft after retrying', async () => {
    const retried = started({ runStatus: 'completed', runOutcome: 'success', delivery: outcome({ conclusion: 'pass' }) });
    start.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} }).mockResolvedValueOnce(retried);
    await startTask(retried, 'Retry me');
    expect(start).toHaveBeenCalledTimes(1);
    contains(byId('remote-queue-error').textContent, [i18n.t('remote.queue.startFailed'), i18n.t('errors.delivery.conflict')]);
    expect(byId('remote-queue-start').matches(':disabled')).toBe(false);
    expect(document.querySelector('[data-testid="remote-queue-result"]')).toBeNull();
    await click(byId('remote-queue-start'));
    expect(start).toHaveBeenCalledTimes(2);
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultDraft'));
    expect(entries()).toEqual(['remote-result-edit', 'remote-result-review-submit']);
    expect(document.querySelector('[data-testid="remote-queue-error"]')).toBeNull();
  });

  it.each<[string, StartRemoteTaskVm, string, string[]]>([
    // A missing draft has nothing to review: the editor takes the old supplement entry's place.
    ['missing result', started({ runStatus: 'completed', runOutcome: 'success', delivery: outcome({ missingResult: true }) }),
      'remote.queue.resultMissing', ['remote-result-edit']],
    ['no draft', started({ runStatus: 'completed', runOutcome: 'success', delivery: null }), 'remote.queue.resultNoDraft', []],
    ['failed outcome', started({ runStatus: 'completed', runOutcome: 'failure', delivery: outcome({ conclusion: null }) }), 'remote.queue.resultFailure', []],
  ])('maps %s to its result status and entries', async (_name, result, key, expected) => {
    await startTask(result);
    expect(byId('remote-queue-result').textContent).toContain(i18n.t(key));
    expect(entries()).toEqual(expected);
  });

  it('disables repeated starts while a start is in flight and shows the result after it resolves', async () => {
    const inFlight = deferred<StartRemoteTaskVm>();
    start.mockReturnValueOnce(inFlight.promise);
    await renderPage();
    await fillDirect('Wait');
    await click(byId('remote-queue-start'));
    expect(start).toHaveBeenCalledTimes(1);
    const button = byId('remote-queue-start');
    expect(button.matches(':disabled')).toBe(true);
    expect(button.textContent).toContain(i18n.t('remote.queue.starting'));
    await click(button);
    expect(start).toHaveBeenCalledTimes(1);
    await act(async () => inFlight.resolve(accepted));
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultAccepted'));
    expect(byId('remote-queue-start').textContent).not.toContain(i18n.t('remote.queue.starting'));
  });

  it('keeps the sheet in flight and shows the result after a board refresh removes the queued row', async () => {
    const inFlight = deferred<StartRemoteTaskVm>();
    start.mockReturnValueOnce(inFlight.promise);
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
    await act(async () => inFlight.resolve(accepted));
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
      stale.resolve(pendingPage({ ...scope, category: 'verify', cursor: null }, [pendingItem('stale')]));
      await Promise.resolve();
    });
    expect(document.querySelector('[data-testid="local-pending-item-stale"]')).toBeNull();
    expect(byId('local-pending-item-fresh')).toBeTruthy();
    await press(byId('local-pending-tab-revise'), 'Enter');
    expect(reviseCalls).toBe(2);
    expect(byId('local-pending-item-revise-2')).toBeTruthy();
  });
});
