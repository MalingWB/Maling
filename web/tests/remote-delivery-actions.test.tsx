/** @vitest-environment jsdom */
import { act } from 'react';
import { expect, it } from 'vitest';
import i18n from '@/i18n';
import type { LocalRunDeliveryVm } from '@/types';
import { absent, byId, click, deferred, draft, group, localTask, locator, page, reads, renderPage, respond, scope, submission } from './remote-task-board-fixture';

const run = { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'run-001' };
const state: LocalRunDeliveryVm = { locator, paused: true, canContinue: true, canAbandon: true, staleAfterChange: false, delivery: null };
function task(status: string) {
  reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [{ ...group.tasks[1], status, localRun: run }] }] });
}

it.each([false, true])('uses draft authority unless the pending summary denies submission (denied: %s)', async denied => {
  const task = { ...group.tasks[1], status: 'running', localRun: run, localDeliveryRevision: 2 };
  reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [task] }] });
  if (denied) reads.listLocalPendingSubmissions.mockImplementation(async q => respond(q, q.category === 'draft'
    ? [submission('two', { state: 'none', resubmittable: false, canAcknowledge: false })] : []));
  reads.reviewLocalDelivery.mockResolvedValue(draft('two'));
  await renderPage();
  await click(byId('local-pending-view-two'));
  expect(absent('remote-delivery-submit')).toBe(denied);
});

it('offers results only after the same local run gains a reviewable revision and keeps accepted results read-only', async () => {
  task('completed');
  const { onSelectRun } = await renderPage();
  expect(byId('remote-open-two')).toBeTruthy();
  expect(absent('local-pending-view-two')).toBe(true);
  const accepted = draft('two', { resubmittable: false, submission: { state: 'accepted' } });
  const published = { ...group.tasks[1], status: 'completed', localRun: run, localDeliveryRevision: accepted.revision };
  reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [published] }] });
  reads.reviewLocalDelivery.mockResolvedValue(accepted);
  await act(async () => reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0]());
  expect(reads.reviewLocalDelivery).not.toHaveBeenCalled();
  expect(absent('remote-abandon-two')).toBe(true);
  await click(byId('local-pending-view-two'));
  expect(reads.getLocalDeliveryState).not.toHaveBeenCalled();
  expect(reads.reviewLocalDelivery).toHaveBeenCalledExactlyOnceWith({ locator, revision: accepted.revision });
  expect(byId('remote-delivery-sheet').textContent).toContain(i18n.t('remote.pending.state.accepted'));
  expect(absent('remote-delivery-submit')).toBe(true);
  expect(onSelectRun).not.toHaveBeenCalled();
});

it('submits an unmatched local draft from its pinned registration, without opening a conversation', async () => {
  const item = submission('off-page', { state: 'none', resubmittable: true, canAcknowledge: false, ...run });
  reads.listLocalPendingSubmissions.mockImplementation(async q => respond(q, q.category === 'draft' ? [item] : []));
  reads.reviewLocalDelivery.mockResolvedValue(draft('off-page'));
  reads.submitLocalDelivery.mockResolvedValue(draft('off-page', { submission: { state: 'accepted' }, resubmittable: false }));
  const { onSelectRun } = await renderPage();
  const row = byId('local-pending-item-off-page');
  expect(row.contains(byId('remote-abandon-off-page'))).toBe(true);
  expect(row.contains(byId('local-pending-view-off-page'))).toBe(true);
  await click(byId('local-pending-view-off-page'));
  await click(byId('remote-delivery-submit'));
  const target = { locator: { ...locator, remoteTaskId: 'off-page' }, revision: 2 };
  expect(reads.reviewLocalDelivery).toHaveBeenCalledExactlyOnceWith(target);
  expect(reads.submitLocalDelivery).toHaveBeenCalledExactlyOnceWith(target);
  expect(absent('remote-delivery-sheet')).toBe(true);
  expect(absent('local-pending-item-off-page')).toBe(true);
  expect(onSelectRun).not.toHaveBeenCalled();
});

it('checks the paused or reserved run after confirmation and rejects a replaced registration before writing', async () => {
  task('running');
  reads.getLocalDeliveryState.mockResolvedValueOnce({ ...state, locator: { ...locator, registrationId: 'replacement' } }).mockResolvedValue(state);
  reads.abandonRemoteTask.mockResolvedValue(undefined);
  await renderPage();
  const confirm = async () => {
    await click(byId('remote-abandon-two'));
    await click(byId('remote-abandon-confirm'));
  };
  await confirm();
  expect(reads.abandonRemoteTask).not.toHaveBeenCalled();
  expect(byId('remote-task-two').querySelector('[role="alert"]')).toBeTruthy();
  await confirm();
  expect(reads.abandonRemoteTask).toHaveBeenCalledExactlyOnceWith(run);
  expect(reads.continueRemoteTask).not.toHaveBeenCalled();
});

it('resolves only the selected active task UUID and blocks repeated writes while checking authority', async () => {
  reads.getRemoteExecutionSummary.mockResolvedValue({ ...scope, syncComplete: true, tasks: [localTask] });
  const { projectId, localTaskId: taskId, runId } = localTask;
  reads.getConversationTaskSummary.mockResolvedValue({ projectId: projectId!, taskId: taskId!, taskUuid: 'live-uuid', runs: [],
    title: 'Local run', runMode: 'direct', autoTitle: false, runHistoryStatus: 'not-loaded', pinned: false });
  const check = deferred<LocalRunDeliveryVm>();
  reads.getLocalDeliveryState.mockReturnValue(check.promise);
  reads.abandonRemoteTask.mockResolvedValue(undefined);
  await renderPage();
  expect(reads.getConversationTaskSummary).not.toHaveBeenCalled();
  await click(byId('remote-abandon-active'));
  expect(reads.abandonRemoteTask).not.toHaveBeenCalled();
  const confirm = byId('remote-abandon-confirm');
  await act(async () => { confirm.click(); confirm.click(); });
  expect(reads.getConversationTaskSummary).toHaveBeenCalledExactlyOnceWith(projectId, taskId);
  expect(reads.getLocalDeliveryState).toHaveBeenCalledTimes(1);
  expect(reads.abandonRemoteTask).not.toHaveBeenCalled();
  await act(async () => check.resolve({ ...state, locator: { ...locator, remoteTaskId: localTask.id } }));
  expect(reads.abandonRemoteTask).toHaveBeenCalledExactlyOnceWith({ projectId, taskId, runId, taskUuid: 'live-uuid' });
});
