/** @vitest-environment jsdom */
import { act } from 'react';
import { expect, it } from 'vitest';
import i18n from '@/i18n';
import type { RemoteIssueProgressVm } from '@/types';
import { byId, click, deferred, group, page, reads, renderPage, scope, select, other } from './remote-task-board-fixture';

const locator = { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, issueId: group.issueId };
const result: RemoteIssueProgressVm = { ...locator, nodes: [
  { id: 'dev', name: 'Implement', state: 'running', round: 1, held: false, requireOutput: false, outputFields: [] },
  { id: 'qa', name: 'Verify totals', state: 'pending', round: 2, held: false, requireOutput: true, executor: 'QA',
    outputFields: [{ key: 'score', kind: 'number', required: true }], instructions: 'Compare all currency totals.' },
] };
const read = reads.getRemoteIssueProgress;
const toggle = () => click(byId(`remote-progress-${group.issueId}`));

it('keeps the same right-aligned toggle beside the heading and expands details on their own line', async () => {
  read.mockResolvedValue(result);
  await renderPage();
  const button = byId(`remote-progress-${group.issueId}`);
  const heading = byId(`remote-group-${group.issueId}`).querySelector('header')!;
  function checkPosition(state: 'closed' | 'open') {
    expect(byId(`remote-progress-${group.issueId}`)).toBe(button);
    expect(button.getAttribute('data-state')).toBe(state);
    expect(button.classList.contains('ml-auto')).toBe(true);
    expect(button.parentElement?.classList.contains('contents')).toBe(true);
    expect(button.parentElement?.parentElement).toBe(heading.parentElement);
    expect(button.nextElementSibling?.classList.contains('basis-full')).toBe(true);
  }
  checkPosition('closed');
  await toggle();
  checkPosition('open');
  await toggle();
  checkPosition('closed');
});

it('reads one expanded issue, not every task, and keeps future nodes read-only', async () => {
  const request = deferred<RemoteIssueProgressVm>();
  read.mockReturnValueOnce(request.promise);
  const { host, onExecuteTask } = await renderPage();
  expect(read).not.toHaveBeenCalled();
  const actions = host.querySelectorAll('[data-testid^="remote-execute-"]').length;
  await toggle();
  expect(host.textContent).toContain(i18n.t('remote.flow.loading'));
  expect(read).toHaveBeenCalledExactlyOnceWith(locator);
  await act(async () => request.resolve(result));
  expect(host.textContent).toContain(i18n.t('remote.flow.pending'));
  const qa = [...host.querySelectorAll('button')].find(b => b.textContent?.includes('Verify totals'))!;
  await click(qa);
  expect(host.textContent).toContain('Compare all currency totals.');
  expect(host.textContent).toContain('score *');
  expect(host.querySelectorAll('[data-testid^="remote-execute-"]')).toHaveLength(actions);
  expect(onExecuteTask).not.toHaveBeenCalled();
  expect(reads.startRemoteQueuedTask).not.toHaveBeenCalled();
  expect(reads.previewRemoteQueuedTask).not.toHaveBeenCalled();
});

it('shares a pending request and refreshes only while expanded', async () => {
  const request = deferred<RemoteIssueProgressVm>();
  read.mockReturnValueOnce(request.promise).mockResolvedValue({ ...result, nodes: [] });
  const { host } = await renderPage(true);
  await toggle();
  await toggle();
  await toggle();
  expect(read).toHaveBeenCalledTimes(1);
  await act(async () => request.resolve(result));
  expect(host.textContent).toContain('Verify totals');
  const refresh = () => act(async () => reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0]());
  await refresh();
  expect(read).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain(i18n.t('remote.flow.empty'));
  await toggle();
  await refresh();
  expect(read).toHaveBeenCalledTimes(2);
});

it('isolates wrong-issue responses, retries and distinguishes an empty flow', async () => {
  read.mockResolvedValueOnce({ ...result, issueId: 'other' }).mockResolvedValueOnce({ ...result, nodes: [] });
  const { host } = await renderPage();
  await toggle();
  expect(host.textContent).not.toContain('Verify totals');
  expect(host.textContent).toContain(i18n.t('remote.flow.unavailable'));
  await click(host.querySelector<HTMLButtonElement>('[role="alert"] button')!);
  expect(host.textContent).toContain(i18n.t('remote.flow.empty'));
  expect(host.textContent).toContain(group.issueTitle);
});

it('does not expose late node information after switching workspaces', async () => {
  const request = deferred<RemoteIssueProgressVm>();
  read.mockReturnValueOnce(request.promise);
  const { host } = await renderPage();
  await toggle();
  await select('remote-board-workspace', other.name);
  await act(async () => request.resolve(result));
  expect(host.textContent).not.toContain('Verify totals');
});
