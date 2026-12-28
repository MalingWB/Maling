/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type {
  LocalPendingCategory, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery,
} from '@/types';
import {
  absent, byId, click, contains, deferred, group, localTask, other, page, press, reads, renderPage, respond, scope,
  select, space, submission, type SubmissionItem, typeInto, unavailable,
} from './remote-task-board-fixture';

const pending = reads.listLocalPendingSubmissions;
const review = reads.reviewLocalDelivery;
const acknowledge = reads.acknowledgeLocalDelivery;
const scopeOf = { workspaceId: space.id, bindingGeneration: scope.bindingGeneration };
const locatorOf = (remoteTaskId: string) => ({ ...scopeOf, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId });

const failed = (remoteTaskId: string, overrides: Partial<SubmissionItem> = {}): LocalPendingItemVm => submission(remoteTaskId, {
  state: 'failed', step: 'upload', field: 'report', resubmittable: false, detail: { code: 'delivery.upload_rejected', field: 'report' }, ...overrides,
});
const uploadUnknown = (remoteTaskId: string): LocalPendingItemVm => submission(remoteTaskId, {
  step: 'upload', field: 'report', detail: { code: 'delivery.upload_unknown', field: 'report' },
});
const corrupt = (remoteTaskId: string): LocalPendingItemVm => ({ kind: 'corrupt', remoteTaskId, updatedAt: 1_757_379_600 });
const listing = (items: Partial<Record<LocalPendingCategory, LocalPendingItemVm[]>>) =>
  pending.mockImplementation(async query => respond(query, items[query.category] ?? []));
function attentionOnly(read: (query: LocalPendingQuery) => LocalPendingPageVm | Promise<LocalPendingPageVm>) {
  pending.mockImplementation(async query => query.category === 'attention' ? read(query) : respond(query, []));
}
const attentionCalls = () => pending.mock.calls.filter(([query]) => query.category === 'attention').map(([query]) => query);
const unsubmitted = (id: string, missingResult = false, overrides: Partial<SubmissionItem> = {}) =>
  submission(id, { state: 'none', step: undefined, missingResult, resubmittable: true, canAcknowledge: false, ...overrides });
const refresh = () => act(async () => reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0]());

describe('local pending submissions', () => {
  it('marks only actionable rows and distinguishes attention, drafts and confirmed errors with one icon badge each', async () => {
    const flagged = { ...group.tasks[0], status: 'running', needsAttention: true };
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [
      flagged, { ...flagged, remoteTaskId: 'auto' }, { ...flagged, remoteTaskId: 'draft' },
      { ...group.tasks[1], status: 'running' }, { ...group.tasks[0], remoteTaskId: 'queued' },
    ] }] });
    listing({ attention: [uploadUnknown('one'), failed('failure'), corrupt('broken')], draft: [unsubmitted('draft')] });
    await renderPage();
    const check = (id: string, key: string, color: string) => {
      const labels = byId(id).querySelectorAll<HTMLElement>('[data-slot="badge"] svg');
      expect(labels, id).toHaveLength(1);
      const badge = labels[0].closest('[data-slot="badge"]')!;
      expect(badge.textContent).toBe(i18n.t(key));
      expect(badge.className).toContain(`bg-gold-${color}/`);
      expect(badge.className).toContain(`text-gold-${color}`);
    };
    check('remote-task-auto', 'remote.auto.attention', 'warning');
    check('remote-task-one', 'remote.pending.tab.attention', 'warning');
    check('remote-task-draft', 'remote.pending.tab.draft', 'attention');
    check('local-pending-item-failure', 'remote.pending.tab.attention', 'danger');
    check('local-pending-item-broken', 'remote.pending.corrupt', 'danger');
    for (const id of ['one', 'draft', 'two', 'queued']) {
      expect(byId(`remote-task-${id}`).textContent).not.toContain(i18n.t('remote.auto.attention'));
    }
    for (const id of ['two', 'queued']) {
      expect(byId(`remote-task-${id}`).querySelector('[data-slot="badge"] svg')).toBeNull();
    }
  });

  it('keeps local deliveries actionable on a failed first board read and reuses the recovered registration', async () => {
    reads.getRemoteTaskBoard.mockRejectedValueOnce({ code: 'multica.network-failed' });
    attentionOnly(q => q.cursor ? respond(q, [submission('other')]) : respond(q, [submission('one')], { nextCursor: 'next' }));
    await renderPage(true);
    expect(byId('remote-board-retry')).toBeTruthy();
    expect(byId('local-pending-item-one')).toBeTruthy();
    expect(pending).toHaveBeenCalledTimes(2);
    for (const [query] of pending.mock.calls) expect(query.registrationId).toBeUndefined();
    expect(byId('local-pending-acknowledge-one')).toBeTruthy();
    expect(review).not.toHaveBeenCalled();
    await click(byId('local-pending-more'));
    expect(attentionCalls()[1]).toEqual({ ...scopeOf, category: 'attention', cursor: 'next', registrationId: page.registrationId });
    await click(byId('remote-board-retry'));
    expect(byId('remote-task-one').contains(byId('local-pending-item-one'))).toBe(true);
    expect(byId('local-pending-item-other')).toBeTruthy();
    expect(pending).toHaveBeenCalledTimes(3);
  });

  it('retires the entire local view if unpinned first pages name different registrations', async () => {
    reads.getRemoteTaskBoard.mockRejectedValueOnce({ code: 'multica.network-failed' });
    pending.mockImplementation(async q => respond(q, q.category === 'attention' ? [submission('other')] : [],
      { registrationId: q.category === 'attention' ? 'reg-other' : page.registrationId }));
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.board.unavailable'));
    expect(absent('local-pending-item-other')).toBe(true);
  });

  it('does not read local deliveries if the initial board read was denied', async () => {
    reads.getRemoteTaskBoard.mockRejectedValueOnce({ code: 'multica.auth-failed' });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.workspaceInaccessible'));
    expect(pending).not.toHaveBeenCalled();
  });

  it('attaches the delivery to its task once; lists only unmatched records separately', async () => {
    listing({ attention: [submission('one', { revision: 4 }), uploadUnknown('ghost-task'), corrupt('broken')] });
    const { host } = await renderPage();
    const section = byId('local-pending');
    expect(section.textContent).toContain(i18n.t('remote.board.local'));
    expect(section.contains(byId('local-pending-item-one'))).toBe(false);
    expect(byId('remote-task-one').contains(byId('local-pending-item-one'))).toBe(true);
    contains(byId('local-pending-item-one').textContent, [i18n.t('remote.pending.tab.attention'),
      i18n.t('remote.pending.step.conclusion'), i18n.t('remote.pending.revision', { revision: 4 })]);
    contains(byId('local-pending-item-ghost-task').textContent, ['ghost-task', i18n.t('remote.pending.step.upload') + ' (report)']);
    expect(byId('local-pending-item-broken').textContent).toContain(i18n.t('remote.pending.corrupt'));
    expect(absent('local-pending-view-broken')).toBe(true);
    expect(host.querySelectorAll('[data-testid^="local-pending-item-"]')).toHaveLength(3);
  });

  it('opens a complete local locator without repeating the same local execution in history', async () => {
    reads.getRemoteExecutionSummary.mockResolvedValue({ ...scope, syncComplete: true,
      tasks: [{ ...localTask, id: 'elsewhere' }, { ...localTask, id: 'incomplete', projectId: '', runId: '' }] });
    listing({ attention: [submission('elsewhere'), submission('incomplete'), submission('ghost'), corrupt('broken')] });
    const { onSelectRun } = await renderPage();
    const open = byId('local-pending-open-elsewhere');
    expect(open.textContent).toContain(i18n.t('remote.board.openRun'));
    expect(byId('local-pending-item-elsewhere').textContent).toContain(localTask.title);
    expect(absent('remote-local-elsewhere')).toBe(true);
    await click(open);
    expect(onSelectRun).toHaveBeenCalledWith('local-project', 'local-task', 'run-a');
    for (const id of ['incomplete', 'ghost', 'broken']) expect(absent('local-pending-open-' + id)).toBe(true);
  });

  it('hides unmatched records while filtering without refetching local pages', async () => {
    listing({ attention: [submission('one')] });
    reads.getRemoteTaskBoard.mockImplementation(async query => query.filter === 'all' ? page : { ...page, groups: [] });
    await renderPage();
    expect(absent('local-pending')).toBe(true);
    await press(byId('remote-filter-finished'), 'Enter');
    expect(byId('local-pending').contains(byId('local-pending-item-one'))).toBe(true);
    await typeInto(byId('task-search-input'), 'GB-7');
    await press(byId('task-search-input'), 'Enter');
    expect(absent('local-pending-item-one')).toBe(true);
    await press(byId('remote-filter-all'), 'Enter');
    expect(byId('remote-task-one').contains(byId('local-pending-item-one'))).toBe(true);
    expect(absent('local-pending')).toBe(true);
    expect(attentionCalls()).toHaveLength(1);
    expect(pending).toHaveBeenCalledTimes(2);
  });

  it('reads two lightweight lists once and never loads drafts on the board', async () => {
    listing({ attention: [submission('unknown-row'), failed('failed-row')], draft: [unsubmitted('one'), unsubmitted('two', true)] });
    const { host } = await renderPage(true);
    expect(pending.mock.calls.map(([q]) => q.category).sort()).toEqual(['attention', 'draft']);
    for (const [q] of pending.mock.calls) expect(q).toMatchObject({ ...scopeOf, cursor: null, registrationId: page.registrationId });
    expect(host.querySelector('[data-testid^="local-pending-tab-"]')).toBeNull();
    expect(byId('remote-task-one').textContent).toContain(i18n.t('remote.pending.tab.draft'));
    expect(byId('remote-task-one').contains(byId('local-pending-view-one'))).toBe(true);
    expect(reads.getLocalDeliveryState).not.toHaveBeenCalled();
    expect(absent('local-pending-acknowledge-one')).toBe(true);
    expect(byId('remote-task-two').textContent).toContain(i18n.t('remote.queue.resultMissing'));
    expect(absent('local-pending-view-two')).toBe(true);
    expect(absent('local-pending-edit-two')).toBe(true);
    expect(review).not.toHaveBeenCalled();
  });

  it('continues a fully matched page and retains later pages on a background refresh', async () => {
    attentionOnly(query => query.cursor ? respond(query, [submission('b')]) : respond(query, [submission('one')], { nextCursor: 'p1' }));
    await renderPage();
    expect(attentionCalls()).toHaveLength(1);
    await click(byId('local-pending-more'));
    expect(attentionCalls()).toHaveLength(2);
    expect(attentionCalls()[1]).toMatchObject({ ...scopeOf, category: 'attention', cursor: 'p1', registrationId: page.registrationId });
    const anchor = byId('local-pending-item-b');
    await refresh();
    expect(byId('local-pending-item-b')).toBe(anchor);
    expect(byId('local-pending-item-one')).toBeTruthy();
    expect(absent('local-pending-more')).toBe(true);
  });

  it('deduplicates a task moving between lists by revision rather than the order of responses', async () => {
    const old = deferred<LocalPendingPageVm>();
    pending.mockImplementation(async query => query.category === 'attention' ? old.promise
      : respond(query, query.category === 'draft' ? [unsubmitted('one', false, { revision: 4 })] : []));
    const { host } = await renderPage();
    await act(async () => old.resolve(respond({ ...scopeOf, category: 'attention', cursor: null }, [failed('one', { revision: 3 })])));
    expect(host.querySelectorAll('[data-testid="local-pending-item-one"]')).toHaveLength(1);
    expect(byId('local-pending-item-one').textContent).toContain(i18n.t('remote.pending.tab.draft'));
    expect(absent('local-pending-acknowledge-one')).toBe(true);
  });

  it('continues even if all records are hidden, retaining only the first and two latest pages', async () => {
    attentionOnly(query => {
      const offset = Number(query.cursor ?? 0);
      return respond(query, offset === 0 ? [] : [submission(`row-${offset}`)], { nextCursor: offset < 3 ? String(offset + 1) : null });
    });
    await renderPage();
    for (let i = 0; i < 3; i++) await click(byId('local-pending-more'));
    expect(attentionCalls().map(query => query.cursor)).toEqual([null, '1', '2', '3']);
    expect(absent('local-pending-item-row-1')).toBe(true);
    expect(byId('local-pending-item-row-2')).toBeTruthy();
    expect(byId('local-pending-item-row-3')).toBeTruthy();
    const back = [...byId('local-pending').querySelectorAll('button')].find(button => button.textContent === i18n.t('common.back'))!;
    await click(back);
    expect(attentionCalls().at(-1)?.cursor).toBeNull();
    expect(absent('local-pending-item-row-3')).toBe(true);
    expect(byId('local-pending-more')).toBeTruthy();
  });

  it('does not reset a continuation if an event arrives while the continuation is loading', async () => {
    const loading = deferred<LocalPendingPageVm>();
    let next = 0;
    attentionOnly(query => {
      if (!query.cursor) return respond(query, [submission('first')], { nextCursor: 'older' });
      if (++next === 1) return loading.promise;
      return respond(query, [submission('older')]);
    });
    await renderPage();
    const more = byId('local-pending-more');
    await act(async () => { more.click(); more.click(); });
    await refresh();
    await refresh();
    expect(attentionCalls().map(query => query.cursor)).toEqual([null, 'older']);
    await act(async () => loading.resolve(respond(attentionCalls()[1], [submission('older')])));
    expect(attentionCalls().map(query => query.cursor)).toEqual([null, 'older', null, 'older']);
    expect(byId('local-pending-item-older')).toBeTruthy();
    expect(absent('local-pending-more')).toBe(true);
  });

  it('keeps loaded rows and retries the same cursor after a load-more failure', async () => {
    let first = true;
    attentionOnly(query => {
      if (!query.cursor) return respond(query, [submission('a')], { nextCursor: 'p1' });
      if (first) { first = false; throw { code: 'multica.network-failed', params: {} }; }
      return respond(query, [submission('b')]);
    });
    const { host } = await renderPage();
    const anchor = byId('local-pending-item-a');
    await click(byId('local-pending-more'));
    expect(attentionCalls()).toHaveLength(2);
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(byId('local-pending-item-a')).toBe(anchor);
    expect(absent('local-pending-item-b')).toBe(true);
    await click(byId('local-pending-retry'));
    expect(attentionCalls()).toHaveLength(3);
    expect(attentionCalls()[2]).toEqual(attentionCalls()[1]);
    expect(byId('local-pending-item-a')).toBe(anchor);
    expect(byId('local-pending-item-b')).toBeTruthy();
    expect(absent('local-pending-retry')).toBe(true);
    expect(absent('local-pending-more')).toBe(true);
  });

  it('shows a retry action when the first page fails or is unavailable and replaces it on success', async () => {
    let attempts = 0;
    attentionOnly(query => {
      if (++attempts === 1) throw { code: 'multica.network-failed', params: {} };
      if (attempts === 2) throw unavailable;
      return respond(query, [submission('recovered')]);
    });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(host.querySelector('[data-testid^="local-pending-item-"]')).toBeNull();
    await click(byId('local-pending-retry'));
    // Unavailable is its own state: neither a failure nor an empty list.
    expect(host.textContent).toContain(i18n.t('remote.pending.unavailable'));
    expect(host.textContent).not.toContain(i18n.t('remote.pending.loadFailed'));
    expect(host.textContent).not.toContain(i18n.t('remote.pending.empty'));
    expect(host.querySelector('[data-testid^="local-pending-item-"]')).toBeNull();
    await click(byId('local-pending-retry'));
    expect(attentionCalls()).toHaveLength(3);
    expect(byId('local-pending-item-recovered')).toBeTruthy();
    expect(absent('local-pending-retry')).toBe(true);
  });

  it('resets and reloads under a replacement registration after board recovery from unavailable', async () => {
    let registrationId = page.registrationId;
    reads.getRemoteTaskBoard.mockImplementation(async () => ({ ...page, registrationId }));
    reads.getRemoteTaskOptions.mockImplementation(async q => ({ ...q, registrationId, items: [], nextCursor: null }));
    attentionOnly(query => {
      if (query.cursor) throw { code: 'multica.runtime-offline', params: {} };
      return query.registrationId === 'reg-b' ? respond(query, [submission('two')]) : respond(query, [submission('one')], { nextCursor: 'p1' });
    });
    const { host } = await renderPage();
    expect(byId('local-pending-item-one')).toBeTruthy();
    await click(byId('local-pending-more'));
    expect(host.textContent).toContain(i18n.t('remote.board.unavailable'));
    expect(absent('local-pending-item-one')).toBe(true);
    // Options and board reads can start in either order under the new registration.
    registrationId = 'reg-b';
    await click(byId('remote-board-retry'));
    expect(pending.mock.calls.filter(([q]) => q.registrationId === 'reg-b' && q.cursor === null)
      .map(([q]) => q.category).sort()).toEqual(['attention', 'draft']);
    expect(attentionCalls()).toHaveLength(3);
    expect(attentionCalls()[2]).toMatchObject({ ...scopeOf, category: 'attention', cursor: null, registrationId: 'reg-b' });
    expect(byId('local-pending-item-two')).toBeTruthy();
    expect(absent('local-pending-item-one')).toBe(true);
  });

  it.each<[string, unknown, string]>([
    ['workspace inaccessible', { code: 'multica.auth-failed', params: {} }, 'remote.taskManagement.workspaceInaccessible'],
    ['login invalidated', { code: 'multica.token-invalid', params: {} }, 'remote.taskManagement.authInvalidated.title'],
  ])('shows %s and hides loaded rows when a pending read is denied', async (_name, error, key) => {
    attentionOnly(query => {
      if (query.cursor) throw error;
      return respond(query, [submission('one')], { nextCursor: 'p1' });
    });
    const { host } = await renderPage();
    expect(byId('local-pending-item-one')).toBeTruthy();
    await click(byId('local-pending-more'));
    expect(host.textContent).toContain(i18n.t(key));
    expect(absent('local-pending')).toBe(true);
    expect(absent('local-pending-item-one')).toBe(true);
  });

  it('rejects an invalid pending page and isolates other categories', async () => {
    pending.mockImplementation(async q => q.category === 'attention'
      ? { ...respond(q, [submission('wrong')]), runtimeId: '' } : respond(q, [unsubmitted('ok')]));
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(byId('local-pending-retry').textContent).toContain(i18n.t('common.retry'));
    expect(absent('local-pending-item-wrong')).toBe(true);
    expect(byId('local-pending-item-ok')).toBeTruthy();
  });

  it('never accepts a pending first page from a previous registration of the same runtime', async () => {
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, registrationId: 'reg-b' });
    reads.getRemoteTaskOptions.mockImplementation(async query => ({ ...query, registrationId: 'reg-b', items: [], nextCursor: null }));
    attentionOnly(query => respond(query, [submission('retired-row')], { registrationId: page.registrationId }));
    await renderPage();
    expect(attentionCalls()).toEqual([{ ...scopeOf, registrationId: 'reg-b', category: 'attention', cursor: null }]);
    expect(byId('remote-board-retry')).toBeTruthy();
    expect(absent('local-pending-item-retired-row')).toBe(true);
    expect(absent('remote-task-one')).toBe(true);
  });

  it('rejects a continuation from another runtime and retires its rows', async () => {
    attentionOnly(q => !q.cursor ? respond(q, [submission('one')], { nextCursor: 'p1' })
      : { ...respond(q, [submission('two')]), runtimeId: 'runtime-b' });
    await renderPage();
    await click(byId('local-pending-more'));
    expect(byId('remote-board-retry')).toBeTruthy();
    expect(absent('local-pending-item-one')).toBe(true);
    expect(absent('local-pending-item-two')).toBe(true);
  });

  it('clears the pending section on workspace switch and ignores the late response from the old workspace', async () => {
    const old = deferred<LocalPendingPageVm>();
    attentionOnly(q => q.workspaceId === space.id ? old.promise : respond(q, [submission('row-ws-b')]));
    reads.getRemoteTaskBoard.mockImplementation(async query => query.workspaceId === other.id
      ? { ...page, workspaceId: other.id, groups: [{ ...group, issueId: 'beta', issueKey: 'GB-9', issueTitle: 'Beta requirement' }] }
      : page);
    const { host } = await renderPage();
    expect(attentionCalls()[0]).toMatchObject({ ...scopeOf, category: 'attention', cursor: null });
    await select('remote-board-workspace', other.name);
    expect(pending.mock.calls.some(([query]) => query.workspaceId === other.id)).toBe(true);
    expect(byId('local-pending-item-row-ws-b')).toBeTruthy();
    await act(async () => old.resolve(respond({ workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'attention', cursor: null },
      [submission('row-ws-a')])));
    expect(absent('local-pending-item-row-ws-a')).toBe(true);
    expect(byId('local-pending-item-row-ws-b')).toBeTruthy();
  });

  it('uses the original run identity when the remote row is not loaded and keeps stale results read-only', async () => {
    listing({ draft: [unsubmitted('remote', false, { projectId: 'p', taskId: 't', runId: 'r', staleAfterChange: true, resubmittable: false })] });
    const { onSelectRun } = await renderPage();
    expect(byId('local-pending-item-remote').textContent).toContain(i18n.t('errors.delivery.stale_after_change'));
    expect(absent('local-pending-acknowledge-remote')).toBe(true);
    await click(byId('local-pending-open-remote'));
    expect(onSelectRun).toHaveBeenCalledExactlyOnceWith('p', 't', 'r');
  });

  it('follows explicit acknowledgement permission even when the failed revision is unchanged', async () => {
    listing({ attention: [failed('one', { resubmittable: false, canAcknowledge: false })] });
    await renderPage();
    expect(byId('local-pending-item-one')).toBeTruthy();
    expect(absent('local-pending-acknowledge-one')).toBe(true);
    listing({ attention: [failed('one', { resubmittable: false, canAcknowledge: true })] });
    await refresh();
    expect(byId('local-pending-acknowledge-one')).toBeTruthy();
    listing({ attention: [failed('one', { resubmittable: false, canAcknowledge: false })] });
    await refresh();
    expect(absent('local-pending-acknowledge-one')).toBe(true);
    expect(acknowledge).not.toHaveBeenCalled();
  });

  it('acknowledges an eligible stop once with no note and removes it locally', async () => {
    listing({ attention: [uploadUnknown('one'), failed('two', { resubmittable: true, canAcknowledge: false })] });
    const write = deferred<void>();
    acknowledge.mockReturnValueOnce(write.promise);
    await renderPage();
    const row = byId('local-pending-item-one');
    contains(row.textContent, [i18n.t('remote.pending.tab.attention'), i18n.t('remote.pending.step.upload'),
      i18n.t('errors.delivery.upload_unknown', { field: 'report' }), i18n.t('remote.pending.acknowledge')]);
    expect(row.querySelector('textarea')).toBeNull();
    expect(absent('local-pending-acknowledge-two')).toBe(true);
    const button = byId('local-pending-acknowledge-one');
    await act(async () => { button.click(); button.click(); });
    expect(button.matches(':disabled')).toBe(true);
    expect(acknowledge).toHaveBeenCalledExactlyOnceWith({ locator: locatorOf('one'), revision: 2 });
    await act(async () => write.resolve());
    expect(absent('local-pending-item-one')).toBe(true);
    expect(pending).toHaveBeenCalledTimes(2);
    expect(review).not.toHaveBeenCalled();
  });

  it('allows retry after a failed acknowledgement and ignores a late completion for a different revision', async () => {
    const write = deferred<void>();
    acknowledge.mockRejectedValueOnce({ code: 'delivery.io', params: {} }).mockReturnValueOnce(write.promise);
    listing({ attention: [failed('one')] });
    await renderPage();
    const button = byId('local-pending-acknowledge-one');
    await click(button);
    expect(button.matches(':disabled')).toBe(false);
    expect(byId('local-pending-item-one').textContent).toContain(i18n.t('errors.delivery.io'));
    await click(button);
    listing({ attention: [failed('one', { revision: 3 })] });
    await refresh();
    await act(async () => write.resolve());
    expect(byId('local-pending-item-one').textContent).toContain(i18n.t('remote.pending.revision', { revision: 3 }));
    expect(byId('local-pending-acknowledge-one').matches(':disabled')).toBe(false);
  });
});
