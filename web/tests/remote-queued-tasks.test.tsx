/** @vitest-environment jsdom */
import { act } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';
import type { RemoteQueuePreviewVm } from '@/types';
import { byId, click, deferred, group, localTask, options, page, press, reads, renderPage, scope, settings, space, typeInto, unavailable } from './remote-task-board-fixture';

const preview = reads.previewRemoteQueuedTask;
const projects = reads.getConversationWorkspaces;
const locator = { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId: 'two' };
const detail: RemoteQueuePreviewVm = {
  ...locator, goal: 'Check refunds', materials: ['API notes'], requirements: ['Cover retries'], feedback: 'Missing edge cases',
  content: 'Task prompt body', canExecute: false,
};
const sheet = () => byId('remote-queue-sheet');
const open = () => click(byId('remote-prepare-two'));
const close = () => press(sheet(), 'Escape');

describe('inline preparation from a queued task', () => {
  beforeEach(() => {
    projects.mockResolvedValue([{ projectId: 'local', name: 'Ledger', workspacePath: '/ledger' }]);
    preview.mockResolvedValue(detail);
  });

  it('loads just the selected task, keeps its original input intact and never claims, starts or submits', async () => {
    const pending = deferred<RemoteQueuePreviewVm>();
    preview.mockReturnValueOnce(pending.promise);
    await renderPage();
    expect(preview).not.toHaveBeenCalled();
    expect(projects).not.toHaveBeenCalled();
    const anchor = byId('remote-task-two');
    vi.clearAllMocks();
    await open();
    expect(sheet().querySelector('[role="status"]')?.textContent).toContain(i18n.t('remote.queue.loadingPreview'));
    expect(preview).toHaveBeenCalledExactlyOnceWith(locator);
    expect(projects).toHaveBeenCalledTimes(1);
    await act(async () => pending.resolve(detail));
    expect(sheet().textContent).toContain('Review');
    expect(sheet().textContent).not.toContain(i18n.t('remote.queue.loadingPreview'));
    await click((await options('remote-queue-project'))[0]);
    expect(byId('remote-queue-project').textContent).toContain('Ledger');
    const supplement = byId('remote-queue-supplement') as HTMLTextAreaElement;
    await typeInto(supplement, 'Local note only');
    expect(supplement.value).toBe('Local note only');
    const original = sheet().querySelector('dl')!.textContent;
    for (const text of [detail.goal, ...detail.materials, ...detail.requirements, detail.feedback]) expect(original).toContain(text);
    expect(original).not.toContain(supplement.value);
    expect(byId('remote-queue-mode').textContent).toBe('Direct');
    expect(byId('remote-queue-start').matches(':disabled')).toBe(true);
    await click(byId('remote-queue-start'));
    const modes = await options('remote-queue-mode');
    expect(modes.map(mode => mode.textContent)).toEqual(['Direct', 'Workflow']);
    await click(modes[1]);
    expect(byId('remote-queue-mode').textContent).toBe('Workflow');
    expect(byId('remote-queue-start').matches(':disabled')).toBe(true);
    await click(byId('remote-queue-start'));
    await close();
    expect(document.querySelector('[data-testid="remote-queue-sheet"]')).toBeNull();
    expect(byId('remote-task-two')).toBe(anchor);
    const called = Object.entries(reads).filter(([, fn]) => vi.isMockFunction(fn) && fn.mock.calls.length);
    expect(called.map(([name]) => name).sort()).toEqual([
      'getAgentRegistry', 'getConversationWorkspaces', 'getWorkflowTemplates', 'previewRemoteQueuedTask',
    ]);
    expect(preview).toHaveBeenCalledTimes(1);
    await open();
    expect((byId('remote-queue-supplement') as HTMLTextAreaElement).value).toBe('');
    expect(byId('remote-queue-mode').textContent).toBe('Direct');
  });

  it('isolates a delayed preview even when reopening the same task', async () => {
    const old = deferred<RemoteQueuePreviewVm>();
    preview.mockReturnValueOnce(old.promise);
    await renderPage();
    await open();
    await close();
    await open();
    await act(async () => old.reject(unavailable));
    expect(sheet().textContent).toContain(detail.goal);
    expect(sheet().querySelector('[role="alert"]')).toBeNull();
  });

  it('retries a failed preview in place without loading another row or re-reading local projects', async () => {
    preview.mockRejectedValueOnce({ code: 'multica.network-failed', params: {} });
    await renderPage();
    await open();
    expect(sheet().querySelector('[role="alert"]')?.textContent).toContain(i18n.t('remote.queue.previewFailed'));
    const retry = [...sheet().querySelectorAll('button')].find(button => button.textContent === i18n.t('common.retry'))!;
    await click(retry);
    expect(preview.mock.calls).toEqual([[locator], [locator]]);
    expect(sheet().textContent).toContain(detail.goal);
    expect(projects).toHaveBeenCalledTimes(1);
    expect(reads.getRemoteTaskBoard).toHaveBeenCalledTimes(1);
  });

  it('never reveals a preview from a different registration of the same runtime', async () => {
    preview.mockResolvedValueOnce({ ...detail, registrationId: 'retired' });
    await renderPage();
    await open();
    expect(document.body.textContent).not.toContain(detail.goal);
    expect(document.querySelector('[data-testid="remote-queue-start"]')).toBeNull();
  });

  it('honors a late workspace denial reported by settings after the preview has closed', async () => {
    const pending = deferred<RemoteQueuePreviewVm>();
    preview.mockReturnValueOnce(pending.promise);
    reads.getRemoteExecutionSummary.mockResolvedValue({ ...scope, syncComplete: true, tasks: [localTask] });
    const { host } = await renderPage();
    await open();
    await close();
    expect(host.textContent).toContain(group.issueTitle);
    expect(host.textContent).toContain(localTask.title);
    await act(async () => pending.reject({ code: 'multica.auth-failed', params: {} }));
    const blocked = { ...settings, inaccessibleWorkspaceIds: [space.id] };
    reads.getMulticaSettings.mockResolvedValue(blocked);
    await act(async () => reads.subscribeRemoteSourceSettingsUpdates.mock.calls.at(-1)![0]());
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.workspaceInaccessible'));
    expect(host.textContent).not.toContain(group.issueTitle);
    expect(host.textContent).not.toContain(localTask.title);
    expect(host.querySelector('[data-testid="remote-prepare-two"]')).toBeNull();
  });

  it('removes both the preview and the board on an explicit workspace denial', async () => {
    preview.mockRejectedValueOnce({ code: 'multica.auth-failed', params: {} });
    await renderPage();
    await open();
    expect(document.querySelector('[data-testid="remote-queue-sheet"]')).toBeNull();
    expect(document.querySelector('[data-testid="remote-task-two"]')).toBeNull();
    expect(document.body.textContent).toContain(i18n.t('remote.taskManagement.workspaceInaccessible'));
  });
});
