/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { getLocalDeliveryState, subscribeRemoteTaskUpdates } from '@/api';
import { RemoteDeliveryNotice } from '@/components/conversation/RemoteDeliveryNotice';
import i18n from '@/i18n';
import type { LocalRunDeliveryVm } from '@/types';

const contains = (text: string | null | undefined, expected: string[]) => { for (const part of expected) expect(text, part).toContain(part); };

vi.mock('@/api');
vi.mock('@/components/conversation/RemoteDeliverySheet', () => ({
  RemoteDeliverySheet: ({ locator, revision, stage }: { locator: { remoteTaskId: string }; revision: number; stage: string }) =>
    <div role="dialog">{locator.remoteTaskId}:{revision}:{stage}</div>,
}));

const run = { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'run-001' };
const current: LocalRunDeliveryVm = {
  locator: { remoteTaskId: 'remote', runtimeId: 'r', workspaceId: 'ws', registrationId: 'reg', bindingGeneration: 1 },
  delivery: { revision: 7, conclusion: 'pass', confirmed: false, missingResult: false, resubmittable: true, submission: { state: 'none' } },
};
const read = vi.mocked(getLocalDeliveryState);
let host: HTMLDivElement;
let root: Root;
let notify: () => void;
const render = (target = run) => act(async () => {
  root.render(<RemoteDeliveryNotice run={target}><p>Local conversation</p></RemoteDeliveryNotice>);
});
const button = (name: string) => host.querySelector<HTMLButtonElement>(`[data-testid="remote-notice-${name}"]`);

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  vi.mocked(subscribeRemoteTaskUpdates).mockImplementation(async callback => {
    notify = callback;
    return () => {};
  });
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('resolves a deep-linked run by its full local identity, and refreshes without remounting the conversation', async () => {
  read.mockResolvedValueOnce(null).mockResolvedValueOnce(current);
  await render();
  expect(read).toHaveBeenCalledExactlyOnceWith(run);
  const conversation = host.querySelector('p');
  await render({ ...run });
  expect(read).toHaveBeenCalledTimes(1);
  expect(button('review')).toBeNull();
  await act(async () => notify());
  expect(host.querySelector('p')).toBe(conversation);
  expect(host.textContent).toContain(i18n.t('remote.queue.resultDraft'));
  await act(async () => button('review')!.click());
  expect(host.querySelector('[role="dialog"]')?.textContent).toBe('remote:7:review');
  read.mockResolvedValue(null);
  await render({ ...run, taskUuid: 'replacement' });
  expect(host.querySelector('[role="dialog"]')).toBeNull();
  expect(button('review')).toBeNull();
});

it('coalesces updates during a read and ignores a late reply from a different project', async () => {
  let release!: (delivery: LocalRunDeliveryVm | null) => void;
  read.mockReturnValueOnce(new Promise(resolve => { release = resolve; })).mockResolvedValueOnce(null);
  await render();
  await act(async () => { notify(); notify(); notify(); });
  expect(read).toHaveBeenCalledTimes(1);
  await act(async () => release(current));
  expect(read).toHaveBeenCalledTimes(2);
  expect(button('edit')).toBeNull();
  read.mockReturnValueOnce(new Promise(resolve => { release = resolve; })).mockResolvedValueOnce(null);
  await act(async () => notify());
  await render({ ...run, projectId: 'other' });
  await act(async () => release(current));
  expect(button('review')).toBeNull();
});

// The desktop's word about the result decides what the notice offers; the submission state alone does not.
it.each([
  ['a failed result taken again', { submission: { state: 'failed' } }, true, true, false],
  ['an unknown result', { submission: { state: 'unknown' }, resubmittable: false }, false, false, true],
  ['a failed result the desktop would not take again', { submission: { state: 'failed' }, resubmittable: false }, false, false, true],
  ['an unsubmitted draft', { submission: { state: 'none' } }, true, true, false],
  ['an unsubmitted draft the desktop would not take', { submission: { state: 'none' }, resubmittable: false }, false, false, true],
  ['a missing draft the desktop would not take', { submission: { state: 'none' }, resubmittable: false, missingResult: true }, false, false, false],
  ['an accepted result', { submission: { state: 'accepted' }, resubmittable: false }, false, false, false],
  ['a result being sent', { submission: { state: 'sending' }, resubmittable: false }, false, false, false],
] as const)('shows only valid actions for %s', async (_name, patch, edit, review, view) => {
  read.mockResolvedValue({ ...current, delivery: { ...current.delivery, ...patch } });
  await render();
  expect(Boolean(button('edit'))).toBe(edit);
  expect(Boolean(button('review'))).toBe(review);
  expect(Boolean(button('view'))).toBe(view);
  if (view) expect(button('view')!.textContent).toBe(i18n.t('remote.pending.view'));
  if (review) expect(button('review')!.textContent).toBe(i18n.t('remote.result.reviewAction'));
});

it('offers a released result for viewing only, with the explanation of its stop', async () => {
  const stopped = { state: 'unknown' as const, step: 'upload' as const, field: 'evidence', detail: { code: 'delivery.released' } };
  read.mockResolvedValue({ ...current, delivery: { ...current.delivery, resubmittable: false, submission: stopped } });
  await render();
  const line = host.querySelector('[data-testid="remote-delivery-notice-line"]')!;
  contains(line.textContent, [i18n.t('remote.queue.resultUnknown'), i18n.t('errors.delivery.released')]);
  expect(line.textContent).not.toContain(i18n.t('remote.delivery.mayDuplicate'));
  // Nothing says "review and submit": the entry is the same "view" the pending rows offer.
  expect(button('edit')).toBeNull();
  expect(button('review')).toBeNull();
  expect(button('view')!.textContent).toBe(i18n.t('remote.pending.view'));
  await act(async () => button('view')!.click());
  expect(host.querySelector('[role="dialog"]')?.textContent).toBe('remote:7:review');
});

it('tells that the task ended in Multica when that is why the submission stopped, with nothing left to edit', async () => {
  read.mockResolvedValue({ ...current, delivery: { ...current.delivery, resubmittable: false,
    submission: { state: 'failed', step: 'conclusion', detail: { code: 'delivery.remote_ended' } } } });
  await render();
  contains(host.querySelector('[data-testid="remote-delivery-notice-line"]')!.textContent,
    // Not "to retry": the desktop would not take this result again.
    [i18n.t('remote.queue.resultUnknown'), i18n.t('errors.delivery.remote_ended')]);
  expect(host.querySelector('[data-testid="remote-delivery-notice-line"]')!.textContent).not.toContain(i18n.t('remote.queue.resultFailed'));
  expect(button('edit')).toBeNull();
  expect(button('review')).toBeNull();
  expect(button('view')).not.toBeNull();
});
