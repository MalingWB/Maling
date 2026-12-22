/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type { LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery } from '@/types';
import {
  byId, click, deferred, group, localTask, other, page, press, reads, renderPage, scope, select, space, typeInto, unavailable,
} from './remote-task-board-fixture';

const pending = reads.listLocalPendingSubmissions;

type SubmissionItem = Extract<LocalPendingItemVm, { kind: 'submission' }>;

function operationIdFor(remoteTaskId: string) {
  let hash = 2_166_136_261;
  for (const char of remoteTaskId) {
    hash ^= char.charCodeAt(0);
    hash = Math.imul(hash, 16_777_619);
  }
  return `00000000-0000-4000-8000-${(hash >>> 0).toString(16).padStart(12, '0')}`;
}

function submission(remoteTaskId: string, overrides: Partial<SubmissionItem> = {}): LocalPendingItemVm {
  return {
    kind: 'submission', remoteTaskId, operationId: operationIdFor(remoteTaskId), updatedAt: 1_757_379_600, revision: 2,
    mode: 'explicit', state: 'unknown', step: 'conclusion', ...overrides,
  };
}

function corrupt(remoteTaskId: string): LocalPendingItemVm {
  return { kind: 'corrupt', remoteTaskId, updatedAt: 1_757_379_600 };
}

function respond(query: LocalPendingQuery, options: {
  items: LocalPendingItemVm[];
  nextCursor?: string | null;
  registrationId?: string;
}): LocalPendingPageVm {
  return {
    workspaceId: query.workspaceId, bindingGeneration: query.bindingGeneration, runtimeId: page.runtimeId,
    registrationId: options.registrationId ?? page.registrationId, category: query.category,
    items: options.items, nextCursor: options.nextCursor ?? null,
  };
}

describe('local pending submissions', () => {
  it('loads the verify first page on entry and resolves requirement titles, remote IDs and corrupt rows', async () => {
    const issueTitle = 'Refund verification requirement';
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, issueTitle }] });
    pending.mockImplementation(async query => respond(query, {
      items: [
        submission('one', { state: 'unknown', step: 'conclusion', revision: 4 }),
        submission('ghost-task', { state: 'intent', step: 'upload', field: 'report' }),
        corrupt('broken'),
      ],
    }));
    const { host } = await renderPage();
    expect(pending).toHaveBeenCalledWith(expect.objectContaining({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify', cursor: null,
    }));
    const section = byId('local-pending');
    expect(section.textContent).toContain(i18n.t('remote.pending.title'));
    const matched = byId('local-pending-item-one');
    expect(matched.textContent).toContain(issueTitle);
    expect(matched.textContent).toContain(i18n.t('remote.pending.state.unknown'));
    expect(matched.textContent).toContain(i18n.t('remote.pending.step.conclusion'));
    expect(matched.textContent).toContain(i18n.t('remote.pending.revision', { revision: 4 }));
    const unmatched = byId('local-pending-item-ghost-task');
    expect(unmatched.textContent).toContain('ghost-task');
    expect(unmatched.textContent).toContain(i18n.t('remote.pending.state.intent'));
    expect(unmatched.textContent).toContain(i18n.t('remote.pending.step.upload'));
    const broken = byId('local-pending-item-broken');
    expect(broken.textContent).toContain(i18n.t('remote.pending.corrupt'));
    expect(broken.textContent).not.toContain(i18n.t('remote.pending.state.intent'));
    expect(broken.textContent).not.toContain(i18n.t('remote.pending.step.upload'));
    expect(host.querySelectorAll('[data-testid^="local-pending-item-"]')).toHaveLength(3);
  });

  it('opens the matching local run from a pending row when the local identity is complete', async () => {
    reads.getRemoteExecutionSummary.mockImplementation(async workspaceId => ({
      ...scope, workspaceId, syncComplete: true,
      tasks: [
        { ...localTask, id: 'one' },
        { ...localTask, id: 'two', projectId: '', runId: '' },
      ],
    }));
    pending.mockImplementation(async query => respond(query, {
      items: [submission('one'), submission('two'), submission('ghost'), corrupt('broken')],
    }));
    const { onSelectRun } = await renderPage();
    const open = byId('local-pending-open-one');
    expect(open.textContent).toContain(i18n.t('remote.board.openRun'));
    await click(open);
    expect(onSelectRun).toHaveBeenCalledWith('local-project', 'local-task', 'run-a');
    expect(document.querySelector('[data-testid="local-pending-open-two"]')).toBeNull();
    expect(document.querySelector('[data-testid="local-pending-open-ghost"]')).toBeNull();
    expect(document.querySelector('[data-testid="local-pending-open-broken"]')).toBeNull();
  });

  it('stays visible and does not refetch when remote filters or search change', async () => {
    pending.mockImplementation(async query => respond(query, { items: [submission('one')] }));
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.pending.title'));
    const row = byId('local-pending-item-one');
    expect(pending).toHaveBeenCalledTimes(1);
    await press(byId('remote-filter-finished'), 'Enter');
    expect(byId('local-pending-item-one')).toBe(row);
    await typeInto(byId('task-search-input'), 'GB-7');
    await press(byId('task-search-input'), 'Enter');
    expect(host.textContent).toContain(i18n.t('remote.pending.title'));
    expect(byId('local-pending-item-one')).toBe(row);
    expect(pending).toHaveBeenCalledTimes(1);
  });

  it('loads each category tab on demand and reuses the cached verify page', async () => {
    pending.mockImplementation(async query => respond(query, { items: [submission(`${query.category}-row`)] }));
    await renderPage();
    expect(pending).toHaveBeenCalledTimes(1);
    expect(pending.mock.calls[0][0]).toMatchObject({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify', cursor: null,
    });
    await press(byId('local-pending-tab-revise'), 'Enter');
    expect(pending).toHaveBeenCalledTimes(2);
    expect(pending.mock.calls[1][0]).toMatchObject({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'revise', cursor: null,
    });
    expect(byId('local-pending-item-revise-row')).toBeTruthy();
    await press(byId('local-pending-tab-continue'), 'Enter');
    expect(pending).toHaveBeenCalledTimes(3);
    expect(pending.mock.calls[2][0]).toMatchObject({ category: 'continue', cursor: null });
    expect(byId('local-pending-item-continue-row')).toBeTruthy();
    await press(byId('local-pending-tab-verify'), 'Enter');
    expect(pending).toHaveBeenCalledTimes(3);
    expect(byId('local-pending-item-verify-row')).toBeTruthy();
  });

  it('continues verify with the previous cursor and returned registration, then removes the more button', async () => {
    pending
      .mockImplementationOnce(async query => respond(query, {
        items: [submission('a')], nextCursor: 'p1',
      }))
      .mockImplementationOnce(async query => respond(query, {
        items: [submission('b')], nextCursor: null,
      }));
    const { host } = await renderPage();
    expect(pending).toHaveBeenCalledTimes(1);
    expect(byId('local-pending-item-a')).toBeTruthy();
    await click(byId('local-pending-more'));
    expect(pending).toHaveBeenCalledTimes(2);
    expect(pending.mock.calls[1][0]).toMatchObject({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify',
      cursor: 'p1', registrationId: page.registrationId,
    });
    expect(byId('local-pending-item-a')).toBeTruthy();
    expect(byId('local-pending-item-b')).toBeTruthy();
    expect(host.querySelector('[data-testid="local-pending-more"]')).toBeNull();
  });

  it('keeps loaded rows and retries the same cursor after a load-more failure', async () => {
    pending
      .mockImplementationOnce(async query => respond(query, {
        items: [submission('a')], nextCursor: 'p1',
      }))
      .mockRejectedValueOnce({ code: 'multica.network-failed', params: {} })
      .mockImplementationOnce(async query => respond(query, {
        items: [submission('b')], nextCursor: null,
      }));
    const { host } = await renderPage();
    const anchor = byId('local-pending-item-a');
    await click(byId('local-pending-more'));
    expect(pending).toHaveBeenCalledTimes(2);
    expect(pending.mock.calls[1][0]).toMatchObject({ cursor: 'p1', registrationId: page.registrationId });
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(byId('local-pending-item-a')).toBe(anchor);
    expect(host.querySelector('[data-testid="local-pending-item-b"]')).toBeNull();
    await click(byId('local-pending-retry'));
    expect(pending).toHaveBeenCalledTimes(3);
    expect(pending.mock.calls[2][0]).toEqual(pending.mock.calls[1][0]);
    expect(byId('local-pending-item-a')).toBe(anchor);
    expect(byId('local-pending-item-b')).toBeTruthy();
    expect(host.querySelector('[data-testid="local-pending-retry"]')).toBeNull();
    expect(host.querySelector('[data-testid="local-pending-more"]')).toBeNull();
  });

  it('shows a retry action when the first page fails and replaces it on success', async () => {
    pending
      .mockRejectedValueOnce({ code: 'multica.network-failed', params: {} })
      .mockImplementationOnce(async query => respond(query, { items: [submission('a')] }));
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(byId('local-pending-retry')).toBeTruthy();
    expect(host.querySelector('[data-testid^="local-pending-item-"]')).toBeNull();
    await click(byId('local-pending-retry'));
    expect(pending).toHaveBeenCalledTimes(2);
    expect(pending.mock.calls[1][0]).toMatchObject({ category: 'verify', cursor: null });
    expect(byId('local-pending-item-a')).toBeTruthy();
    expect(host.querySelector('[data-testid="local-pending-retry"]')).toBeNull();
  });

  it('shows unavailable without rows when local pending delivery is unavailable', async () => {
    pending.mockRejectedValueOnce(unavailable);
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.pending.unavailable'));
    expect(host.querySelector('[data-testid^="local-pending-item-"]')).toBeNull();
    expect(host.textContent).not.toContain(i18n.t('remote.pending.empty'));
    expect(byId('local-pending-retry')).toBeTruthy();
  });

  it('retries an unavailable first page and shows recovered rows', async () => {
    pending.mockRejectedValueOnce(unavailable).mockImplementationOnce(async query => respond(query, { items: [submission('recovered')] }));
    await renderPage();
    await click(byId('local-pending-retry'));
    expect(pending).toHaveBeenCalledTimes(2);
    expect(byId('local-pending-item-recovered')).toBeTruthy();
  });

  it('resets and reloads under a replacement registration after board recovery from unavailable', async () => {
    let boards = 0;
    reads.getRemoteTaskBoard.mockImplementation(async () => (++boards === 1 ? page : { ...page, registrationId: 'reg-b' }));
    pending
      .mockImplementationOnce(async query => respond(query, { items: [submission('one')], nextCursor: 'p1' }))
      .mockRejectedValueOnce({ code: 'multica.runtime-offline', params: {} })
      .mockImplementation(async query => respond(query, { items: [submission('two')], registrationId: 'reg-b' }));
    const { host } = await renderPage();
    expect(byId('local-pending-item-one')).toBeTruthy();
    await click(byId('local-pending-more'));
    expect(host.textContent).toContain(i18n.t('remote.pending.unavailable'));
    expect(host.querySelector('[data-testid="local-pending-item-one"]')).toBeNull();
    await click(byId('remote-board-retry'));
    expect(pending).toHaveBeenCalledTimes(3);
    expect(pending.mock.calls[2][0]).toMatchObject({ category: 'verify', cursor: null, registrationId: 'reg-b' });
    expect(byId('local-pending-item-two')).toBeTruthy();
    expect(host.querySelector('[data-testid="local-pending-item-one"]')).toBeNull();
  });

  it('shows workspace inaccessible when a pending read is denied', async () => {
    pending.mockRejectedValueOnce({ code: 'multica.auth-failed', params: {} });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.workspaceInaccessible'));
    expect(host.querySelector('[data-testid="local-pending"]')).toBeNull();
  });

  it('enters the login-invalidated state and hides loaded rows on token-invalid', async () => {
    pending
      .mockImplementationOnce(async query => respond(query, { items: [submission('one')], nextCursor: 'p1' }))
      .mockRejectedValueOnce({ code: 'multica.token-invalid', params: {} });
    const { host } = await renderPage();
    expect(byId('local-pending-item-one')).toBeTruthy();
    await click(byId('local-pending-more'));
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.authInvalidated.title'));
    expect(host.querySelector('[data-testid="local-pending"]')).toBeNull();
    expect(host.querySelector('[data-testid="local-pending-item-one"]')).toBeNull();
  });

  it('clears the pending section on workspace switch and ignores the late response from the old workspace', async () => {
    const old = deferred<LocalPendingPageVm>();
    pending
      .mockReturnValueOnce(old.promise)
      .mockImplementation(async query => respond(query, { items: [submission(`row-${query.workspaceId}`)] }));
    reads.getRemoteTaskBoard.mockImplementation(async query => query.workspaceId === other.id
      ? { ...page, workspaceId: other.id, groups: [{ ...group, issueId: 'beta', issueKey: 'GB-9', issueTitle: 'Beta requirement' }] }
      : page);
    const { host } = await renderPage();
    expect(pending).toHaveBeenCalledTimes(1);
    expect(pending.mock.calls[0][0]).toMatchObject({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify', cursor: null,
    });
    await select('remote-board-workspace', other.name);
    expect(pending.mock.calls.some(([query]) => query.workspaceId === other.id)).toBe(true);
    expect(byId('local-pending-item-row-ws-b')).toBeTruthy();
    await act(async () => old.resolve(respond({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify', cursor: null,
    }, { items: [submission('row-ws-a')] })));
    expect(host.querySelector('[data-testid="local-pending-item-row-ws-a"]')).toBeNull();
    expect(byId('local-pending-item-row-ws-b')).toBeTruthy();
  });
});
