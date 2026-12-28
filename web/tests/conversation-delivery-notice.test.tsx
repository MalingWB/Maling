/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { abandonRemoteTask, continueRemoteTask, getLocalDeliveryState, subscribeRemoteTaskUpdates } from '@/api';
import { RemoteDeliveryNotice } from '@/components/conversation/RemoteDeliveryNotice';
import i18n from '@/i18n';
import type { LocalRunDeliveryVm } from '@/types';

const contains = (text: string | null | undefined, expected: string[]) => { for (const part of expected) expect(text, part).toContain(part); };

vi.mock('@/api');
vi.mock('@/components/conversation/RemoteDeliverySheet', () => ({
  RemoteDeliverySheet: ({ locator, revision, readOnly }: { locator: { remoteTaskId: string }; revision: number; readOnly: boolean }) =>
    <div role="dialog">{locator.remoteTaskId}:{revision}:{readOnly ? 'view' : 'review'}</div>,
}));

const run = { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'run-001' };
const current = {
  locator: { remoteTaskId: 'remote', runtimeId: 'r', workspaceId: 'ws', registrationId: 'reg', bindingGeneration: 1 },
  paused: false, canContinue: false, canAbandon: true, staleAfterChange: false,
  delivery: { revision: 7, conclusion: 'pass', missingResult: false, resubmittable: true, submission: { state: 'none' } },
} satisfies LocalRunDeliveryVm;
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

it.each([
  ['unknown', { submission: { state: 'unknown' }, resubmittable: false }],
  ['failed', { submission: { state: 'failed' } }],
  ['no authority', { resubmittable: false }],
  ['accepted', { submission: { state: 'accepted' }, resubmittable: false }],
  ['sending', { submission: { state: 'sending' }, resubmittable: false }],
] as const)('keeps %s results viewable but never offers another submission', async (_name, patch) => {
  read.mockResolvedValue({ ...current, canAbandon: false, delivery: { ...current.delivery, ...patch } });
  await render();
  expect(button('edit')).toBeNull();
  expect(button('review')).toBeNull();
  expect(button('abandon')).toBeNull();
  await act(async () => button('view')!.click());
  expect(host.querySelector('[role="dialog"]')?.textContent).toBe('remote:7:view');
});

it.each(['delivery.released', 'delivery.remote_ended'])('reports %s from its terminal detail only', async code => {
  read.mockResolvedValue({ ...current, canAbandon: false, delivery: { ...current.delivery, resubmittable: false,
    submission: { state: 'unknown', step: 'upload', field: 'evidence', detail: { code } } } });
  await render();
  expect(host.textContent).toContain(i18n.t('errors.' + code));
  expect(button('review')).toBeNull();
  expect(button('view')).not.toBeNull();
});

it('keeps one result across questions, blocks stale output, and replaces it when a new revision arrives', async () => {
  read.mockResolvedValue(current);
  await render();
  await act(async () => button('review')!.click());
  const dialog = () => host.querySelector('[role="dialog"]')?.textContent;
  await act(async () => notify());
  expect(dialog()).toBe('remote:7:review');
  read.mockResolvedValue({ ...current, staleAfterChange: true });
  await act(async () => notify());
  expect(dialog()).toBe('remote:7:view');
  expect(host.textContent).toContain(i18n.t('errors.delivery.stale_after_change'));
  read.mockResolvedValue({ ...current, delivery: { ...current.delivery, revision: 8 } });
  await act(async () => notify());
  expect(dialog()).toBe('remote:8:review');
  expect(host.querySelectorAll('[role="dialog"]')).toHaveLength(1);
});

it('asks for a first result without offering submission or an editor', async () => {
  read.mockResolvedValue({ ...current, delivery: { ...current.delivery, missingResult: true, conclusion: null } });
  await render();
  contains(host.textContent, [i18n.t('remote.queue.resultMissing')]);
  for (const action of ['edit', 'review', 'view']) expect(button(action)).toBeNull();
});

it('continues the exact paused run once, blocks competing actions and settles after refresh', async () => {
  let release!: () => void;
  vi.mocked(continueRemoteTask).mockReturnValueOnce(new Promise<void>(resolve => { release = resolve; }));
  read.mockResolvedValueOnce({ ...current, delivery: null, paused: true, canContinue: true }).mockResolvedValue(current);
  await render();
  expect(host.textContent).toContain(i18n.t('remote.delivery.paused'));
  await act(async () => { button('continue')!.click(); button('continue')!.click(); });
  expect(continueRemoteTask).toHaveBeenCalledExactlyOnceWith(run);
  expect(button('continue')!.disabled).toBe(true);
  expect(button('abandon')!.disabled).toBe(true);
  await act(async () => release());
  expect(button('continue')).toBeNull();
  expect(button('abandon')!.disabled).toBe(false);
});

it('confirms abandonment, exposes a recoverable failure and honors revoked access', async () => {
  vi.mocked(abandonRemoteTask).mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
  read.mockResolvedValue({ ...current, delivery: null, paused: true, canContinue: false });
  await render();
  expect(button('continue')).toBeNull();
  await act(async () => button('abandon')!.click());
  expect(abandonRemoteTask).not.toHaveBeenCalled();
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="remote-notice-abandon-confirm"]')!.click());
  expect(abandonRemoteTask).toHaveBeenCalledExactlyOnceWith(run);
  expect(host.textContent).toContain(i18n.t('errors.delivery.conflict'));
  expect(button('abandon')!.disabled).toBe(false);
  read.mockResolvedValue({ ...current, delivery: null, canAbandon: false });
  await act(async () => notify());
  expect(host.querySelector('[data-testid="remote-delivery-notice-line"]')).toBeNull();
});
