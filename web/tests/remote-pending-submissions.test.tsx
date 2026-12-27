/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type {
  LocalDeliveryDraftVm, LocalManualCheckVm, LocalPendingCategory, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery, RemoteSubmissionOutcomeVm,
} from '@/types';
import {
  absent, byId, click, contains, deferred, draft, group, localTask, other, page, press, reads, renderPage, respond, scope,
  select, space, submission, type SubmissionItem, typeInto, unavailable,
} from './remote-task-board-fixture';

const pending = reads.listLocalPendingSubmissions;
const review = reads.reviewLocalDelivery;
const save = reads.saveLocalDelivery;
const submit = reads.submitLocalDelivery;
const manualCheck = reads.recordLocalManualCheck;
const scopeOf = { workspaceId: space.id, bindingGeneration: scope.bindingGeneration };
const locatorOf = (remoteTaskId: string) => ({ ...scopeOf, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId });

// A rejected result nothing was written for, and an unsubmitted draft: the desktop takes both again.
const failed = (remoteTaskId: string, overrides: Partial<SubmissionItem> = {}): LocalPendingItemVm => submission(remoteTaskId, {
  state: 'failed', step: 'upload', field: 'report', resubmittable: true, detail: { code: 'delivery.upload_rejected', field: 'report' }, ...overrides,
});
const uploadUnknown = (remoteTaskId: string): LocalPendingItemVm => submission(remoteTaskId, {
  step: 'upload', field: 'report', detail: { code: 'delivery.upload_unknown', field: 'report' },
});
const corrupt = (remoteTaskId: string): LocalPendingItemVm => ({ kind: 'corrupt', remoteTaskId, updatedAt: 1_757_379_600 });
const note = (remoteTaskId: string) => byId(`local-pending-manual-note-${remoteTaskId}`) as HTMLTextAreaElement;
const noteSubmit = (remoteTaskId: string) => byId(`local-pending-manual-submit-${remoteTaskId}`) as HTMLButtonElement;
const listing = (items: Partial<Record<LocalPendingCategory, LocalPendingItemVm[]>>) =>
  pending.mockImplementation(async query => respond(query, items[query.category] ?? []));
function verifyOnly(read: (query: LocalPendingQuery) => LocalPendingPageVm | Promise<LocalPendingPageVm>) {
  pending.mockImplementation(async query => query.category === 'verify' ? read(query) : respond(query, []));
}
const verifyCalls = () => pending.mock.calls.filter(([query]) => query.category === 'verify').map(([query]) => query);
const unsubmitted = (id: string, missingResult = false, overrides: Partial<SubmissionItem> = {}) =>
  submission(id, { state: 'none', step: undefined, missingResult, resubmittable: true, ...overrides });
const refresh = () => act(async () => reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0]());

describe('local pending submissions', () => {
  it('keeps local deliveries actionable on a failed first board read and reuses the recovered registration', async () => {
    reads.getRemoteTaskBoard.mockRejectedValueOnce({ code: 'multica.network-failed' });
    verifyOnly(q => q.cursor ? respond(q, [submission('other')]) : respond(q, [submission('one')], { nextCursor: 'next' }));
    review.mockResolvedValue(draft('one'));
    await renderPage(true);
    expect(byId('remote-board-retry')).toBeTruthy();
    expect(byId('local-pending-item-one')).toBeTruthy();
    expect(pending).toHaveBeenCalledTimes(3);
    for (const [query] of pending.mock.calls) expect(query.registrationId).toBeUndefined();
    await click(byId('local-pending-view-one'));
    expect(review).toHaveBeenCalledExactlyOnceWith({ locator: locatorOf('one'), revision: 2 });
    await press(byId('remote-delivery-sheet'), 'Escape');
    await click(byId('local-pending-more'));
    expect(verifyCalls()[1]).toEqual({ ...scopeOf, category: 'verify', cursor: 'next', registrationId: page.registrationId });
    await click(byId('remote-board-retry'));
    expect(byId('remote-task-one').contains(byId('local-pending-item-one'))).toBe(true);
    expect(byId('local-pending-item-other')).toBeTruthy();
    expect(pending).toHaveBeenCalledTimes(4);
  });

  it('retires the entire local view if unpinned first pages name different registrations', async () => {
    reads.getRemoteTaskBoard.mockRejectedValueOnce({ code: 'multica.network-failed' });
    pending.mockImplementation(async q => respond(q, q.category === 'verify' ? [submission('other')] : [],
      { registrationId: q.category === 'verify' ? 'reg-other' : page.registrationId }));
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
    listing({ verify: [submission('one', { revision: 4 }), uploadUnknown('ghost-task'), corrupt('broken')] });
    const { host } = await renderPage();
    const section = byId('local-pending');
    expect(section.textContent).toContain(i18n.t('remote.board.local'));
    expect(section.contains(byId('local-pending-item-one'))).toBe(false);
    expect(byId('remote-task-one').contains(byId('local-pending-item-one'))).toBe(true);
    contains(byId('local-pending-item-one').textContent, [i18n.t('remote.pending.tab.verify'),
      i18n.t('remote.pending.step.conclusion'), i18n.t('remote.pending.revision', { revision: 4 })]);
    contains(byId('local-pending-item-ghost-task').textContent, ['ghost-task', i18n.t('remote.pending.step.upload') + ' (report)']);
    expect(byId('local-pending-item-broken').textContent).toContain(i18n.t('remote.pending.corrupt'));
    expect(absent('local-pending-view-broken')).toBe(true);
    expect(host.querySelectorAll('[data-testid^="local-pending-item-"]')).toHaveLength(3);
  });

  it('opens a complete local locator without repeating the same local execution in history', async () => {
    reads.getRemoteExecutionSummary.mockResolvedValue({ ...scope, syncComplete: true,
      tasks: [{ ...localTask, id: 'elsewhere' }, { ...localTask, id: 'incomplete', projectId: '', runId: '' }] });
    listing({ verify: [submission('elsewhere'), submission('incomplete'), submission('ghost'), corrupt('broken')] });
    const { onSelectRun } = await renderPage();
    const open = byId('local-pending-open-elsewhere');
    expect(open.textContent).toContain(i18n.t('remote.board.openRun'));
    expect(byId('local-pending-item-elsewhere').textContent).toContain(localTask.title);
    expect(absent('remote-local-elsewhere')).toBe(true);
    await click(open);
    expect(onSelectRun).toHaveBeenCalledWith('local-project', 'local-task', 'run-a');
    for (const id of ['incomplete', 'ghost', 'broken']) expect(absent('local-pending-open-' + id)).toBe(true);
  });

  it('keeps pending tasks reachable without a permanent empty panel or refetch on filter changes', async () => {
    listing({ verify: [submission('one')] });
    reads.getRemoteTaskBoard.mockImplementation(async query => query.filter === 'all' ? page : { ...page, groups: [] });
    await renderPage();
    expect(absent('local-pending')).toBe(true);
    await press(byId('remote-filter-finished'), 'Enter');
    expect(byId('local-pending').contains(byId('local-pending-item-one'))).toBe(true);
    await typeInto(byId('task-search-input'), 'GB-7');
    await press(byId('task-search-input'), 'Enter');
    expect(byId('local-pending').contains(byId('local-pending-item-one'))).toBe(true);
    await press(byId('remote-filter-all'), 'Enter');
    expect(byId('remote-task-one').contains(byId('local-pending-item-one'))).toBe(true);
    expect(absent('local-pending')).toBe(true);
    expect(verifyCalls()).toHaveLength(1);
    expect(pending).toHaveBeenCalledTimes(3);
  });

  it('reads three lightweight lists once and never loads drafts until the user opens one', async () => {
    listing({ verify: [submission('verify-row')], revise: [failed('revise-row')], draft: [unsubmitted('one'), unsubmitted('two', true)] });
    const { host } = await renderPage(true);
    expect(pending.mock.calls.map(([q]) => q.category).sort()).toEqual(['draft', 'revise', 'verify']);
    for (const [q] of pending.mock.calls) expect(q).toMatchObject({ ...scopeOf, cursor: null, registrationId: page.registrationId });
    expect(host.querySelector('[data-testid^="local-pending-tab-"]')).toBeNull();
    expect(byId('remote-task-one').textContent).toContain(i18n.t('remote.pending.tab.draft'));
    expect(byId('local-pending-view-one').textContent).toContain(i18n.t('remote.result.reviewAction'));
    expect(absent('local-pending-manual-check-one')).toBe(true);
    expect(byId('remote-task-two').textContent).toContain(i18n.t('remote.queue.resultMissing'));
    expect(absent('local-pending-view-two')).toBe(true);
    expect(byId('local-pending-edit-two')).toBeTruthy();
    expect(review).not.toHaveBeenCalled();
  });

  it('continues a fully matched page and retains later pages on a background refresh', async () => {
    verifyOnly(query => query.cursor ? respond(query, [submission('b')]) : respond(query, [submission('one')], { nextCursor: 'p1' }));
    await renderPage();
    expect(verifyCalls()).toHaveLength(1);
    await click(byId('local-pending-more'));
    expect(verifyCalls()).toHaveLength(2);
    expect(verifyCalls()[1]).toMatchObject({ ...scopeOf, category: 'verify', cursor: 'p1', registrationId: page.registrationId });
    const anchor = byId('local-pending-item-b');
    await refresh();
    expect(byId('local-pending-item-b')).toBe(anchor);
    expect(byId('local-pending-item-one')).toBeTruthy();
    expect(absent('local-pending-more')).toBe(true);
  });

  it('deduplicates a task moving between lists by revision rather than the order of responses', async () => {
    const old = deferred<LocalPendingPageVm>();
    pending.mockImplementation(async query => query.category === 'revise' ? old.promise
      : respond(query, query.category === 'draft' ? [submission('one', { state: 'none', revision: 4, resubmittable: true })] : []));
    const { host } = await renderPage();
    await act(async () => old.resolve(respond({ ...scopeOf, category: 'revise', cursor: null }, [failed('one', { revision: 3 })])));
    expect(host.querySelectorAll('[data-testid="local-pending-item-one"]')).toHaveLength(1);
    expect(byId('local-pending-item-one').textContent).toContain(i18n.t('remote.pending.tab.draft'));
    expect(absent('local-pending-manual-check-one')).toBe(true);
  });

  it('continues even if all records are hidden, retaining only the first and two latest pages', async () => {
    verifyOnly(query => {
      const offset = Number(query.cursor ?? 0);
      return respond(query, offset === 0 ? [] : [submission(`row-${offset}`)], { nextCursor: offset < 3 ? String(offset + 1) : null });
    });
    await renderPage();
    for (let i = 0; i < 3; i++) await click(byId('local-pending-more'));
    expect(verifyCalls().map(query => query.cursor)).toEqual([null, '1', '2', '3']);
    expect(absent('local-pending-item-row-1')).toBe(true);
    expect(byId('local-pending-item-row-2')).toBeTruthy();
    expect(byId('local-pending-item-row-3')).toBeTruthy();
    const back = [...byId('local-pending').querySelectorAll('button')].find(button => button.textContent === i18n.t('common.back'))!;
    await click(back);
    expect(verifyCalls().at(-1)?.cursor).toBeNull();
    expect(absent('local-pending-item-row-3')).toBe(true);
    expect(byId('local-pending-more')).toBeTruthy();
  });

  it('does not reset a continuation if an event arrives while the continuation is loading', async () => {
    const loading = deferred<LocalPendingPageVm>();
    let next = 0;
    verifyOnly(query => {
      if (!query.cursor) return respond(query, [submission('first')], { nextCursor: 'older' });
      if (++next === 1) return loading.promise;
      return respond(query, [submission('older')]);
    });
    await renderPage();
    const more = byId('local-pending-more');
    await act(async () => { more.click(); more.click(); });
    await refresh();
    await refresh();
    expect(verifyCalls().map(query => query.cursor)).toEqual([null, 'older']);
    await act(async () => loading.resolve(respond(verifyCalls()[1], [submission('older')])));
    expect(verifyCalls().map(query => query.cursor)).toEqual([null, 'older', null, 'older']);
    expect(byId('local-pending-item-older')).toBeTruthy();
    expect(absent('local-pending-more')).toBe(true);
  });

  it('keeps loaded rows and retries the same cursor after a load-more failure', async () => {
    let first = true;
    verifyOnly(query => {
      if (!query.cursor) return respond(query, [submission('a')], { nextCursor: 'p1' });
      if (first) { first = false; throw { code: 'multica.network-failed', params: {} }; }
      return respond(query, [submission('b')]);
    });
    const { host } = await renderPage();
    const anchor = byId('local-pending-item-a');
    await click(byId('local-pending-more'));
    expect(verifyCalls()).toHaveLength(2);
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(byId('local-pending-item-a')).toBe(anchor);
    expect(absent('local-pending-item-b')).toBe(true);
    await click(byId('local-pending-retry'));
    expect(verifyCalls()).toHaveLength(3);
    expect(verifyCalls()[2]).toEqual(verifyCalls()[1]);
    expect(byId('local-pending-item-a')).toBe(anchor);
    expect(byId('local-pending-item-b')).toBeTruthy();
    expect(absent('local-pending-retry')).toBe(true);
    expect(absent('local-pending-more')).toBe(true);
  });

  it('shows a retry action when the first page fails or is unavailable and replaces it on success', async () => {
    let attempts = 0;
    verifyOnly(query => {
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
    expect(verifyCalls()).toHaveLength(3);
    expect(byId('local-pending-item-recovered')).toBeTruthy();
    expect(absent('local-pending-retry')).toBe(true);
  });

  it('resets and reloads under a replacement registration after board recovery from unavailable', async () => {
    let registrationId = page.registrationId;
    reads.getRemoteTaskBoard.mockImplementation(async () => ({ ...page, registrationId }));
    reads.getRemoteTaskOptions.mockImplementation(async q => ({ ...q, registrationId, items: [], nextCursor: null }));
    verifyOnly(query => {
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
      .map(([q]) => q.category).sort()).toEqual(['draft', 'revise', 'verify']);
    expect(verifyCalls()).toHaveLength(3);
    expect(verifyCalls()[2]).toMatchObject({ ...scopeOf, category: 'verify', cursor: null, registrationId: 'reg-b' });
    expect(byId('local-pending-item-two')).toBeTruthy();
    expect(absent('local-pending-item-one')).toBe(true);
  });

  it.each<[string, unknown, string]>([
    ['workspace inaccessible', { code: 'multica.auth-failed', params: {} }, 'remote.taskManagement.workspaceInaccessible'],
    ['login invalidated', { code: 'multica.token-invalid', params: {} }, 'remote.taskManagement.authInvalidated.title'],
  ])('shows %s and hides loaded rows when a pending read is denied', async (_name, error, key) => {
    verifyOnly(query => {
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
    pending.mockImplementation(async q => q.category === 'verify'
      ? { ...respond(q, [submission('wrong')]), runtimeId: '' } : respond(q, q.category === 'revise' ? [failed('ok')] : []));
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(byId('local-pending-retry').textContent).toContain(i18n.t('common.retry'));
    expect(absent('local-pending-item-wrong')).toBe(true);
    expect(byId('local-pending-item-ok')).toBeTruthy();
  });

  it('never accepts a pending first page from a previous registration of the same runtime', async () => {
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, registrationId: 'reg-b' });
    reads.getRemoteTaskOptions.mockImplementation(async query => ({ ...query, registrationId: 'reg-b', items: [], nextCursor: null }));
    verifyOnly(query => respond(query, [submission('retired-row')], { registrationId: page.registrationId }));
    await renderPage();
    expect(verifyCalls()).toEqual([{ ...scopeOf, registrationId: 'reg-b', category: 'verify', cursor: null }]);
    expect(byId('remote-board-retry')).toBeTruthy();
    expect(absent('local-pending-item-retired-row')).toBe(true);
    expect(absent('remote-task-one')).toBe(true);
  });

  it('rejects a continuation from another runtime and retires its rows', async () => {
    verifyOnly(q => !q.cursor ? respond(q, [submission('one')], { nextCursor: 'p1' })
      : { ...respond(q, [submission('two')]), runtimeId: 'runtime-b' });
    await renderPage();
    await click(byId('local-pending-more'));
    expect(byId('remote-board-retry')).toBeTruthy();
    expect(absent('local-pending-item-one')).toBe(true);
    expect(absent('local-pending-item-two')).toBe(true);
  });

  it('clears the pending section on workspace switch and ignores the late response from the old workspace', async () => {
    const old = deferred<LocalPendingPageVm>();
    verifyOnly(q => q.workspaceId === space.id ? old.promise : respond(q, [submission('row-ws-b')]));
    reads.getRemoteTaskBoard.mockImplementation(async query => query.workspaceId === other.id
      ? { ...page, workspaceId: other.id, groups: [{ ...group, issueId: 'beta', issueKey: 'GB-9', issueTitle: 'Beta requirement' }] }
      : page);
    const { host } = await renderPage();
    expect(verifyCalls()[0]).toMatchObject({ ...scopeOf, category: 'verify', cursor: null });
    await select('remote-board-workspace', other.name);
    expect(pending.mock.calls.some(([query]) => query.workspaceId === other.id)).toBe(true);
    expect(byId('local-pending-item-row-ws-b')).toBeTruthy();
    await act(async () => old.resolve(respond({ workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify', cursor: null },
      [submission('row-ws-a')])));
    expect(absent('local-pending-item-row-ws-a')).toBe(true);
    expect(byId('local-pending-item-row-ws-b')).toBeTruthy();
  });

  it('shows inline badges with state, step and stop reason, edit on failed rows only', async () => {
    listing({
      verify: [uploadUnknown('unknown-row')],
      revise: [failed('failed-row'), failed('defect-row', { field: undefined, step: 'create_defect', ordinal: 1,
        detail: { code: 'delivery.create_defect_unknown', ordinal: 1 } })],
    });
    const failedDraft = { conclusion: 'fail' as const, reason: 'Why' };
    review.mockResolvedValueOnce(draft('failed-row', failedDraft)).mockResolvedValue(draft('defect-row', { ...failedDraft, writable: false }));
    const { host } = await renderPage();
    expect(host.querySelector('[data-testid^="local-pending-tab-"]')).toBeNull();
    const unknownRow = byId('local-pending-item-unknown-row').textContent;
    contains(unknownRow, [i18n.t('remote.pending.tab.verify'), `${i18n.t('remote.pending.step.upload')} (report)`,
      i18n.t('errors.delivery.upload_unknown', { field: 'report' }), i18n.t('remote.pending.revision', { revision: 2 })]);
    // The badge already says "to verify": only the sheet spells out the possible duplicate.
    expect(unknownRow).not.toContain(i18n.t('remote.delivery.mayDuplicate'));
    // An unknown outcome is only reviewed from its sheet; a failed row is edited in place.
    expect(absent('local-pending-edit-unknown-row')).toBe(true);
    contains(byId('local-pending-view-unknown-row').textContent, [i18n.t('remote.pending.view')]);
    contains(byId('local-pending-manual-check-unknown-row').textContent, [i18n.t('remote.pending.manualCheckAction')]);
    // The stop ordinal counts the way the defect list does: the second proposal is "#2".
    for (const [id, stop] of [
      ['failed-row', i18n.t('errors.delivery.upload_rejected', { field: 'report' })],
      ['defect-row', `${i18n.t('remote.pending.step.create_defect')} #2`],
    ] as const) {
      contains(byId(`local-pending-item-${id}`).textContent, [i18n.t('remote.pending.tab.revise'), stop]);
      contains(byId(`local-pending-edit-${id}`).textContent, [i18n.t('remote.delivery.edit')]);
    }
    await click(byId('local-pending-edit-failed-row'));
    await act(async () => {});
    expect(review).toHaveBeenCalledExactlyOnceWith({ locator: locatorOf('failed-row'), revision: 2 });
    expect(byId('remote-delivery-sheet').textContent).toContain(i18n.t('remote.delivery.editTitle'));
    // A row left by an earlier process has no claim context: its edit entry lands on a read-only review.
    await press(byId('remote-delivery-sheet'), 'Escape');
    await act(async () => {});
    await click(byId('local-pending-edit-defect-row'));
    await act(async () => {});
    expect(review.mock.calls[1][0]).toEqual({ locator: locatorOf('defect-row'), revision: 2 });
    contains(byId('remote-delivery-sheet').textContent, [i18n.t('remote.delivery.reviewTitle'), i18n.t('remote.delivery.readOnly')]);
    for (const id of ['remote-delivery-edit', 'remote-delivery-submit']) expect(byId(id).matches(':disabled'), id).toBe(true);
  });

  it('keeps every row the desktop would not take again read-only, whatever its state: no edit entry and a review called "view"', async () => {
    const stopped = (remoteTaskId: string, code: string) => submission(remoteTaskId, { step: 'upload', field: 'report', detail: { code } });
    listing({
      verify: [stopped('released-row', 'delivery.released'), stopped('ended-row', 'delivery.remote_ended'), uploadUnknown('unknown-row')],
      // A failed result and an unsubmitted draft are refused the same way when the desktop says so.
      revise: [failed('failed-ended-row', { resubmittable: false, detail: { code: 'delivery.remote_ended' } })],
      draft: [unsubmitted('closed-row', false, { resubmittable: false })],
    });
    const refused = (remoteTaskId: string, submission: RemoteSubmissionOutcomeVm): LocalDeliveryDraftVm =>
      draft(remoteTaskId, { conclusion: 'fail', reason: 'Why', resubmittable: false, submission });
    review.mockResolvedValue(refused('failed-ended-row', { state: 'failed', step: 'upload', field: 'report', detail: { code: 'delivery.remote_ended' } }));
    await renderPage();
    // Each stop reads as its own explanation where every stop reason is shown.
    contains(byId('local-pending-item-released-row').textContent, [i18n.t('remote.pending.tab.verify'),
      `${i18n.t('remote.pending.step.upload')} (report)`, i18n.t('errors.delivery.released')]);
    contains(byId('local-pending-item-ended-row').textContent, [i18n.t('remote.pending.tab.verify'), i18n.t('errors.delivery.remote_ended')]);
    contains(byId('local-pending-item-unknown-row').textContent, [i18n.t('errors.delivery.upload_unknown', { field: 'report' })]);
    contains(byId('local-pending-item-failed-ended-row').textContent, [i18n.t('remote.pending.tab.revise'), i18n.t('errors.delivery.remote_ended')]);
    contains(byId('local-pending-item-closed-row').textContent, [i18n.t('remote.pending.tab.draft')]);
    // The field alone decides: a failed row or a draft loses its edit entry, and its review is no
    // longer announced as a way to submit.
    for (const id of ['released-row', 'ended-row', 'unknown-row', 'failed-ended-row', 'closed-row']) {
      expect(absent(`local-pending-edit-${id}`), id).toBe(true);
      expect(byId(`local-pending-view-${id}`).textContent, id).toContain(i18n.t('remote.pending.view'));
      expect(byId(`local-pending-view-${id}`).textContent, id).not.toContain(i18n.t('remote.result.reviewAction'));
    }
    // The manual note stays where it was: it records the handling and never touches the delivery.
    for (const id of ['released-row', 'ended-row', 'unknown-row', 'failed-ended-row']) {
      contains(byId(`local-pending-manual-check-${id}`).textContent, [i18n.t('remote.pending.manualCheckAction')]);
    }
    expect(absent('local-pending-manual-check-closed-row')).toBe(true);

    await click(byId('local-pending-view-failed-ended-row'));
    await act(async () => {});
    expect(review).toHaveBeenCalledExactlyOnceWith({ locator: locatorOf('failed-ended-row'), revision: 2 });
    const sheet = byId('remote-delivery-sheet').textContent;
    contains(sheet, [i18n.t('remote.delivery.reviewTitle'), i18n.t('errors.delivery.remote_ended'), i18n.t('remote.delivery.readOnly')]);
    for (const id of ['remote-delivery-edit', 'remote-delivery-confirm', 'remote-delivery-submit']) expect(absent(id), id).toBe(true);
    expect(submit).not.toHaveBeenCalled();
    expect(save).not.toHaveBeenCalled();
  });

  it('records a manual note inline, sends the request once and removes the row without refetching', async () => {
    listing({ verify: [uploadUnknown('manual-row')] });
    const recorded = deferred<LocalManualCheckVm>();
    manualCheck.mockReturnValueOnce(recorded.promise);
    await renderPage();
    expect(absent('local-pending-manual-note-manual-row')).toBe(true);
    await click(byId('local-pending-manual-check-manual-row'));
    expect(note('manual-row').placeholder).toBe(i18n.t('remote.pending.manualPlaceholder'));
    expect(byId('local-pending').textContent).toContain(i18n.t('remote.pending.manualHint'));
    expect(noteSubmit('manual-row').matches(':disabled')).toBe(true);
    await typeInto(note('manual-row'), '  Checked the settlement log  ');
    expect(noteSubmit('manual-row').matches(':disabled')).toBe(false);
    await click(noteSubmit('manual-row'));
    expect(manualCheck).toHaveBeenCalledTimes(1);
    expect(manualCheck.mock.calls[0][0]).toEqual({ locator: locatorOf('manual-row'), revision: 2, note: 'Checked the settlement log' });
    expect(noteSubmit('manual-row').matches(':disabled')).toBe(true);
    expect(noteSubmit('manual-row').textContent).toContain(i18n.t('remote.pending.manualRecording'));
    await click(noteSubmit('manual-row'));
    expect(manualCheck).toHaveBeenCalledTimes(1);
    await act(async () => recorded.resolve({ remoteTaskId: 'manual-row', revision: 2 }));
    // The desktop already hides a handled row: it is dropped here without reading the list again.
    expect(absent('local-pending-item-manual-row')).toBe(true);
    expect(verifyCalls()).toHaveLength(1);
    expect(absent('local-pending')).toBe(true);
  });

  it.each(['delivery.authority_unavailable', 'delivery.conflict'])(
    'keeps the row and shows the localized error when the note fails with %s, and closes the editor on cancel', async (code) => {
      listing({ verify: [uploadUnknown('retry-row')] });
      manualCheck.mockRejectedValueOnce({ code, params: {} }).mockResolvedValue({ remoteTaskId: 'retry-row', revision: 2 });
      await renderPage();
      await click(byId('local-pending-manual-check-retry-row'));
      await typeInto(note('retry-row'), '中'.repeat(1366));
      expect(byId('local-pending-manual-limit-retry-row').textContent).toContain(i18n.t('remote.pending.manualTooLong'));
      expect(noteSubmit('retry-row').matches(':disabled')).toBe(true);
      await typeInto(note('retry-row'), 'Verified manually');
      expect(absent('local-pending-manual-limit-retry-row')).toBe(true);
      await click(noteSubmit('retry-row'));
      const alert = byId('local-pending-manual-error-retry-row');
      expect(alert.getAttribute('role')).toBe('alert');
      expect(alert.textContent).toContain(i18n.t(`errors.${code}`));
      expect(note('retry-row').value).toBe('Verified manually');
      expect(noteSubmit('retry-row').matches(':disabled')).toBe(false);
      expect(verifyCalls()).toHaveLength(1);
      // Cancel folds the editor away without a request; reopening starts from an empty note.
      await click(byId('local-pending-manual-cancel-retry-row'));
      expect(absent('local-pending-manual-note-retry-row')).toBe(true);
      expect(byId('local-pending-item-retry-row')).toBeTruthy();
      await click(byId('local-pending-manual-check-retry-row'));
      expect(note('retry-row').value).toBe('');
      await typeInto(note('retry-row'), 'Verified manually');
      await click(noteSubmit('retry-row'));
      expect(manualCheck).toHaveBeenCalledTimes(2);
      expect(manualCheck.mock.calls[1][0]).toEqual(manualCheck.mock.calls[0][0]);
      expect(absent('local-pending-item-retry-row')).toBe(true);
    });

  it('keeps a saved draft reachable until it is submitted', async () => {
    listing({ revise: [failed('saved-row')] });
    const saved = draft('saved-row', { revision: 3, conclusion: 'fail', reason: 'Edited', submission: { state: 'none' } });
    // The edit entry reads the listed revision; the saved draft is read back when it is reopened.
    review.mockResolvedValueOnce(draft('saved-row', { conclusion: 'fail', reason: 'Old' })).mockResolvedValue(saved);
    save.mockResolvedValue(saved);
    submit.mockResolvedValue({ ...saved, submission: { state: 'accepted' } });
    await renderPage();
    await click(byId('local-pending-edit-saved-row'));
    await act(async () => {});
    expect(byId('remote-delivery-conclusion-fail').getAttribute('aria-pressed')).toBe('true');
    await typeInto(byId('remote-delivery-reason'), 'Edited');
    await click(byId('remote-delivery-save'));
    expect(save.mock.calls[0][0]).toMatchObject({ locator: locatorOf('saved-row'), revision: 2 });
    await act(async () => {});
    // The sheet now reviews the returned revision; the board updates that row locally.
    expect(review).toHaveBeenCalledTimes(1);
    expect(byId('remote-delivery-sheet').textContent).toContain(i18n.t('remote.delivery.reviewTitle'));
    const readsBeforeClose = pending.mock.calls.length;
    await press(byId('remote-delivery-sheet'), 'Escape');
    expect(pending.mock.calls.length).toBe(readsBeforeClose);
    const reopen = byId('local-pending-view-saved-row');
    expect(reopen.textContent).toContain(i18n.t('remote.result.reviewAction'));
    await click(reopen);
    await act(async () => {});
    expect(review.mock.calls[1][0]).toEqual({ locator: locatorOf('saved-row'), revision: 3 });
    expect(byId('remote-delivery-submit').textContent).toContain(i18n.t('remote.delivery.submit'));
    // A submit that only failed its checks leaves the draft unsubmitted: its way back stays.
    submit.mockRejectedValueOnce({ code: 'delivery.confirmation_required', params: {} });
    await click(byId('remote-delivery-submit'));
    await act(async () => {});
    expect(absent('local-pending-view-saved-row')).toBe(false);
    await click(byId('remote-delivery-submit'));
    expect(submit.mock.calls[1][0]).toEqual({ locator: locatorOf('saved-row'), revision: 3 });
    for (const id of ['local-pending-view-saved-row', 'remote-delivery-sheet']) expect(absent(id), id).toBe(true);
  });

  it('closes the inline editor and the open sheet on a replacement registration and ignores late responses', async () => {
    let boards = 0;
    reads.getRemoteTaskBoard.mockImplementation(async () => (++boards === 1 ? page : { ...page, registrationId: 'reg-b' }));
    reads.getRemoteTaskOptions.mockImplementation(async q => ({ ...q, registrationId: boards > 1 ? 'reg-b' : page.registrationId, items: [], nextCursor: null }));
    verifyOnly(query => respond(query, query.registrationId === 'reg-b'
      ? [submission('new-row')] : [submission('old-row'), submission('other-row')],
    { registrationId: query.registrationId ?? page.registrationId }));
    const lateNote = deferred<LocalManualCheckVm>();
    const lateDraft = deferred<LocalDeliveryDraftVm>();
    manualCheck.mockReturnValueOnce(lateNote.promise);
    review.mockReturnValueOnce(lateDraft.promise);
    const { host } = await renderPage();
    await click(byId('local-pending-manual-check-old-row'));
    await typeInto(note('old-row'), 'Checked');
    await click(noteSubmit('old-row'));
    await click(byId('local-pending-view-other-row'));
    expect(manualCheck).toHaveBeenCalledTimes(1);
    expect(review).toHaveBeenCalledTimes(1);
    expect(byId('remote-delivery-sheet').textContent).toContain(i18n.t('remote.delivery.loading'));

    await click(host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('common.refresh')}"]`)!);
    await act(async () => {});
    for (const id of ['remote-delivery-sheet', 'local-pending-manual-note-old-row', 'local-pending-item-old-row']) {
      expect(absent(id), id).toBe(true);
    }
    expect(byId('local-pending-item-new-row')).toBeTruthy();
    const readsBefore = pending.mock.calls.length;
    await act(async () => {
      lateNote.resolve({ remoteTaskId: 'old-row', revision: 2 });
      lateDraft.resolve(draft('other-row', { reason: 'Late secret' }));
    });
    expect(pending.mock.calls.length).toBe(readsBefore);
    for (const id of ['remote-delivery-sheet', 'local-pending-manual-error-old-row']) expect(absent(id), id).toBe(true);
    expect(document.body.textContent).not.toContain('Late secret');
    expect(byId('local-pending-item-new-row')).toBeTruthy();
  });
});
