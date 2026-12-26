/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { getLocalDeliveryState, subscribeRemoteTaskUpdates } from '@/api';
import { RemoteDeliveryNotice } from '@/components/conversation/RemoteDeliveryNotice';
import i18n from '@/i18n';
import type { LocalRunDeliveryVm } from '@/types';

vi.mock('@/api');
vi.mock('@/components/conversation/RemoteDeliverySheet', () => ({
  RemoteDeliverySheet: ({ locator, revision, stage }: { locator: { remoteTaskId: string }; revision: number; stage: string }) =>
    <div role="dialog">{locator.remoteTaskId}:{revision}:{stage}</div>,
}));

const run = { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'run-001' };
const current: LocalRunDeliveryVm = {
  locator: { remoteTaskId: 'remote', runtimeId: 'r', workspaceId: 'ws', registrationId: 'reg', bindingGeneration: 1 },
  delivery: { revision: 7, conclusion: 'pass', confirmed: false, missingResult: false, submission: { state: 'none' } },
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

it.each([
  ['failed', true, true], ['unknown', false, true], ['accepted', false, false], ['sending', false, false],
] as const)('shows only valid actions for %s', async (state, edit, review) => {
  read.mockResolvedValue({ ...current, delivery: { ...current.delivery, submission: { state } } });
  await render();
  expect(Boolean(button('edit'))).toBe(edit);
  expect(Boolean(button('review'))).toBe(review);
});
