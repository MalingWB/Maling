/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';
import type { RemoteExecutionSummaryVm, RemoteTaskBoardPageVm } from '@/types';
import { byId, click, deferred, group, localTask, other, page, reads, renderPage, scope, select, settings, space } from './remote-task-board-fixture';

// Only stub dialog bodies: their own suites exercise connection and address changes.
vi.mock('@/components/conversation/MulticaConnectDialog', () => ({
  MulticaConnectDialog: ({ open }: { open: boolean }) => open ? <div data-testid="connect-dialog" /> : null,
}));
vi.mock('@/components/conversation/MulticaConnectionSettingsDialog', () => ({
  MulticaConnectionSettingsDialog: ({ open }: { open: boolean }) => open ? <div data-testid="address-settings-dialog" /> : null,
}));

const board = reads.getRemoteTaskBoard;
const summary = reads.getRemoteExecutionSummary;
const history = reads.getRemoteExecutionHistory;
const settingsChanged = () => act(async () => reads.subscribeRemoteSourceSettingsUpdates.mock.calls.at(-1)![0]());
const tasksChanged = () => act(async () => reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0]());
function button(text: string) {
  const match = [...document.querySelectorAll('button')].find(el => el.textContent === text || el.getAttribute('aria-label') === text);
  if (!match) throw new Error(`Missing button ${text}`);
  return match;
}
const refresh = () => click(button(i18n.t('common.refresh')));
const otherPage = { ...page, workspaceId: other.id, groups: [{ ...group, issueTitle: 'New workspace' }] };

describe('remote task connection and membership', () => {
  it.each(['connect', 'address-settings'])('opens the %s dialog alone and never reads tasks while disconnected', async dialog => {
    reads.getMulticaSettings.mockResolvedValue({ ...settings, connected: false, workspaces: [], activeWorkspaceId: null });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('conversation.sidebar.remoteTasks.emptyTitle', { source: 'Multica' }));
    expect(host.querySelector('[data-testid="remote-board-toolbar"]')).toBeNull();
    const label = dialog === 'connect' ? i18n.t('conversation.sidebar.remoteTasks.connectButton', { source: 'Multica' })
      : i18n.t('conversation.sidebar.remoteTasks.connectionSettings');
    await click(button(label));
    expect([...host.querySelectorAll('[data-testid$="-dialog"]')]).toEqual([byId(`${dialog}-dialog`)]);
    expect(board).not.toHaveBeenCalled();
    expect(reads.requestMulticaWorkspaceSync).not.toHaveBeenCalled();
  });

  it('discovers membership without a board request and uses the configured platform URL', async () => {
    reads.getMulticaSettings.mockResolvedValueOnce({ ...settings, workspaces: [], activeWorkspaceId: null });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('conversation.sidebar.remoteTasks.noWorkspacesBound', { source: 'Multica' }));
    expect(board).not.toHaveBeenCalled();
    expect(reads.getRemoteTaskOptions).not.toHaveBeenCalled();
    expect(reads.requestMulticaWorkspaceSync).toHaveBeenCalledTimes(1);
    const platform = i18n.t('remote.taskManagement.openPlatform', { source: 'Multica' });
    await click(button(platform));
    expect(reads.openExternalUrl).toHaveBeenCalledWith(settings.multicaAppUrl);
    reads.getMulticaSettings.mockResolvedValue({ ...settings, multicaAppUrl: null });
    await settingsChanged();
    expect(host.querySelector(`[aria-label="${platform}"]`)).toBeNull();
    expect(byId('remote-board-toolbar').contains(byId('task-search-input'))).toBe(true);
    expect(board).toHaveBeenCalledTimes(1);
  });

  it('prioritizes an invalidated settings snapshot over connected empty membership', async () => {
    const empty = { ...settings, workspaces: [], activeWorkspaceId: null };
    reads.getMulticaSettings.mockResolvedValueOnce(empty);
    const { host } = await renderPage();
    const noWorkspaces = i18n.t('conversation.sidebar.remoteTasks.noWorkspacesBound', { source: 'Multica' });
    expect(host.textContent).toContain(noWorkspaces);
    const invalidated = { ...empty, authInvalidated: true };
    reads.getMulticaSettings.mockResolvedValue(invalidated);
    await settingsChanged();
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.authInvalidated.title'));
    expect(host.textContent).not.toContain(noWorkspaces);
    await click(button(i18n.t('remote.taskManagement.authInvalidated.reconnect')));
    expect(host.contains(byId('connect-dialog'))).toBe(true);
    expect(board).not.toHaveBeenCalled();
  });

  it('does not mistake a failed settings read for an empty membership or a disconnected account', async () => {
    reads.getMulticaSettings.mockRejectedValueOnce({ code: 'multica.network-failed', params: {} });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.syncUnavailable'));
    expect(board).not.toHaveBeenCalled();
    await click(button(i18n.t('common.retry')));
    expect(host.textContent).toContain(group.issueTitle);
  });

  it('reads the active workspace once under StrictMode, without waiting for the local summary', async () => {
    reads.getMulticaSettings.mockResolvedValue({ ...settings, workspaces: [other, space] });
    summary.mockReturnValue(new Promise(() => {}));
    const { host } = await renderPage(true);
    expect(host.textContent).toContain(group.issueTitle);
    expect(reads.getMulticaSettings).toHaveBeenCalledTimes(1);
    expect(board).toHaveBeenCalledExactlyOnceWith(expect.objectContaining(scope));
    expect(reads.getRemoteTaskOptions).toHaveBeenCalledTimes(1);
    expect(reads.listLocalPendingSubmissions).toHaveBeenCalledTimes(2);
    for (const category of ['draft', 'attention']) {
      expect(reads.listLocalPendingSubmissions).toHaveBeenCalledWith(expect.objectContaining({ category, cursor: null }));
    }
    expect(summary).toHaveBeenCalledExactlyOnceWith(space.id);
    expect(history).not.toHaveBeenCalled();
  });

  it('does not block a switch on a slow read or preference write and ignores the old response', async () => {
    const old = deferred<RemoteTaskBoardPageVm>();
    board.mockReturnValueOnce(old.promise).mockResolvedValue(otherPage);
    reads.setActiveMulticaWorkspace.mockReturnValue(new Promise(() => {}));
    const { host } = await renderPage();
    await select('remote-board-workspace', other.name);
    expect(reads.setActiveMulticaWorkspace).toHaveBeenCalledExactlyOnceWith(other.id);
    expect(board.mock.calls.map(([query]) => query.workspaceId)).toEqual([space.id, other.id]);
    expect(host.textContent).toContain('New workspace');
    await act(async () => old.resolve(page));
    expect(host.textContent).not.toContain(group.issueTitle);
    expect(host.textContent).toContain('New workspace');
  });

  it('retires an old binding before accepting responses for the same workspace ID', async () => {
    const old = deferred<RemoteTaskBoardPageVm>();
    const current = deferred<RemoteTaskBoardPageVm>();
    const bindingGeneration = scope.bindingGeneration + 1;
    board.mockResolvedValueOnce(page).mockReturnValueOnce(old.promise).mockReturnValueOnce(current.promise);
    const { host } = await renderPage();
    expect(host.textContent).toContain(group.issueTitle);
    await tasksChanged();
    reads.getMulticaSettings.mockResolvedValue({ ...settings, bindingGeneration });
    summary.mockResolvedValue({ ...scope, bindingGeneration, tasks: [], syncComplete: true });
    await settingsChanged();
    expect(board).toHaveBeenLastCalledWith(expect.objectContaining({ ...scope, bindingGeneration }));
    expect(host.textContent).not.toContain(group.issueTitle);
    await act(async () => old.resolve(page));
    expect(host.textContent).not.toContain(group.issueTitle);
    await act(async () => current.resolve({ ...page, bindingGeneration, groups: [{ ...group, issueTitle: 'Replacement' }] }));
    expect(host.textContent).toContain('Replacement');
  });

  it('evicts all rows and reuses the connection flow when a refresh reports an invalid token', async () => {
    const { host } = await renderPage();
    board.mockRejectedValueOnce({ code: 'multica.token-invalid', params: {} });
    await refresh();
    expect(host.textContent).not.toContain(group.issueTitle);
    expect(host.querySelector('[data-testid="remote-board-toolbar"]')).toBeNull();
    await settingsChanged();
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.authInvalidated.title'));
    await click(button(i18n.t('remote.taskManagement.authInvalidated.reconnect')));
    expect(host.contains(byId('connect-dialog'))).toBe(true);
  });

  it('applies a hidden membership removal on return without publishing late workspace data', async () => {
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    const { host } = await renderPage();
    const old = deferred<RemoteTaskBoardPageVm>();
    board.mockReturnValueOnce(old.promise).mockResolvedValue(otherPage);
    await tasksChanged();
    visibility.mockReturnValue('hidden');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    reads.getMulticaSettings.mockResolvedValue({ ...settings, workspaces: [other], activeWorkspaceId: other.id });
    await settingsChanged();
    expect(reads.getMulticaSettings).toHaveBeenCalledTimes(1);
    visibility.mockReturnValue('visible');
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    await act(async () => old.resolve(page));
    expect(host.textContent).not.toContain(group.issueTitle);
    expect(host.textContent).toContain('New workspace');
  });
});

describe('task events and authorized local session links', () => {
  const active = { ...scope, syncComplete: true, tasks: [localTask] };
  const saved = { ...localTask, id: 'done', status: 'completed', runId: 'run-b', title: 'Saved session' };
  const linked = { ...page, groups: [{ ...group, tasks: [
    { ...group.tasks[0], remoteTaskId: localTask.id, status: 'running' },
    { ...group.tasks[0], remoteTaskId: saved.id, status: 'completed' },
    { ...group.tasks[0], remoteTaskId: 'remote-only', status: 'running' },
  ] }] };

  it('coalesces a burst during a pending read, keeps existing rows and does not fetch unopened history', async () => {
    const pending = deferred<RemoteTaskBoardPageVm>();
    board.mockResolvedValueOnce(page).mockReturnValueOnce(pending.promise);
    const { host } = await renderPage();
    await tasksChanged();
    await tasksChanged();
    await tasksChanged();
    expect(board).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain(group.issueTitle);
    await act(async () => pending.resolve(page));
    expect(board).toHaveBeenCalledTimes(3);
    expect(history).not.toHaveBeenCalled();
  });

  it('does not let queued refreshes overwrite a token invalidation from the in-flight read', async () => {
    const pending = deferred<RemoteTaskBoardPageVm>();
    board.mockResolvedValueOnce(page).mockReturnValueOnce(pending.promise).mockResolvedValue(page);
    const { host } = await renderPage();
    await tasksChanged();
    await tasksChanged();
    expect(board).toHaveBeenCalledTimes(2);
    await act(async () => pending.reject({ code: 'multica.token-invalid', params: {} }));
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.authInvalidated.title'));
    expect(host.textContent).not.toContain(group.issueTitle);
    expect(board).toHaveBeenCalledTimes(2);
  });

  it('matches live and on-demand history links by task, not by issue, and keeps unmatched local sessions independent', async () => {
    board.mockResolvedValue(linked);
    summary.mockResolvedValue(active);
    const pending = deferred<RemoteExecutionSummaryVm>();
    history.mockReturnValueOnce(pending.promise);
    const { host, onSelectRun } = await renderPage();
    expect(history).not.toHaveBeenCalled();
    await click(byId('remote-open-active'));
    expect(onSelectRun).toHaveBeenCalledExactlyOnceWith('local-project', 'local-task', 'run-a');
    await click(byId('remote-local-history'));
    expect(history).toHaveBeenCalledExactlyOnceWith(space.id);
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.historyLoading'));
    expect(byId('remote-task-active').contains(byId('remote-open-active'))).toBe(true);
    const unmatched = { ...saved, id: 'past', runId: 'run-c', title: 'Past run' };
    await act(async () => pending.resolve({ ...active, tasks: [unmatched, saved] }));
    expect(host.querySelector('[data-testid="remote-open-remote-only"]')).toBeNull();
    expect(host.querySelector('[data-testid="remote-local-done"]')).toBeNull();
    await click(byId('remote-open-done'));
    expect(onSelectRun).toHaveBeenLastCalledWith('local-project', 'local-task', 'run-b');
    await click(byId('remote-local-past'));
    expect(onSelectRun).toHaveBeenLastCalledWith('local-project', 'local-task', 'run-c');
  });

  it('keeps saved sessions navigable after an isolated execution transport failure', async () => {
    board.mockResolvedValue(linked);
    summary.mockResolvedValueOnce(active).mockRejectedValue(new Error('summary unavailable'));
    history.mockResolvedValue({ ...active, tasks: [saved] });
    const { host, onSelectRun } = await renderPage();
    await click(byId('remote-local-history'));
    await tasksChanged();
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.executionUnavailable'));
    expect(host.textContent).toContain(group.issueTitle);
    await click(byId('remote-open-done'));
    expect(onSelectRun).toHaveBeenCalledExactlyOnceWith('local-project', 'local-task', 'run-b');
  });

  it('rechecks a denied workspace through the board before reading options and local sessions again', async () => {
    const denied = { code: 'multica.auth-failed', params: {} };
    const blocked = { ...settings, inaccessibleWorkspaceIds: [space.id] };
    const retry = deferred<RemoteTaskBoardPageVm>();
    summary.mockResolvedValue(active);
    const { host } = await renderPage();
    expect(host.textContent).toContain(localTask.title);
    board.mockRejectedValueOnce(denied).mockReturnValueOnce(retry.promise);
    reads.getMulticaSettings.mockResolvedValue(blocked);
    await tasksChanged();
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.workspaceInaccessible'));
    reads.getRemoteTaskOptions.mockClear().mockRejectedValue(denied);
    reads.listLocalPendingSubmissions.mockClear();
    summary.mockClear().mockResolvedValue({ ...scope, syncComplete: false, tasks: [] });
    await click(button(i18n.t('common.retry')));
    expect(board).toHaveBeenCalledTimes(3);
    expect(reads.getRemoteTaskOptions).not.toHaveBeenCalled();
    expect(summary).not.toHaveBeenCalled();
    expect(reads.listLocalPendingSubmissions).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain(group.issueTitle);
    expect(host.textContent).not.toContain(localTask.title);
    reads.getMulticaSettings.mockResolvedValue(settings);
    reads.getRemoteTaskOptions.mockResolvedValue({ ...scope, registrationId: page.registrationId, projectId: null, items: [], nextCursor: null });
    summary.mockResolvedValue(active);
    await act(async () => retry.resolve(page));
    expect(host.textContent).toContain(group.issueTitle);
    expect(host.textContent).toContain(localTask.title);
    expect(reads.getRemoteTaskOptions).toHaveBeenCalledTimes(1);
    expect(summary).toHaveBeenCalledExactlyOnceWith(space.id);
  });

  it('drops links and remote rows on a summary denial and ignores a late history response', async () => {
    board.mockResolvedValue(linked);
    summary.mockResolvedValueOnce(active).mockResolvedValueOnce({ ...scope, syncComplete: false, tasks: [] });
    const pending = deferred<RemoteExecutionSummaryVm>();
    history.mockReturnValue(pending.promise);
    const { host } = await renderPage();
    await click(byId('remote-local-history'));
    await tasksChanged();
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.workspaceInaccessible'));
    await act(async () => pending.resolve({ ...active, tasks: [saved] }));
    expect(history).toHaveBeenCalledTimes(1);
    expect(host.textContent).not.toContain(group.issueTitle);
    expect(host.textContent).not.toContain(saved.title);
    expect(host.querySelector('[data-testid^="remote-open-"]')).toBeNull();
    await click(button(i18n.t('common.retry')));
    expect(host.textContent).toContain(group.issueTitle);
    expect(host.querySelector('[data-testid="remote-open-done"]')).toBeNull();
  });
});
