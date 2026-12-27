/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import type { LocalDeliveryDraftVm, RemoteDeliveryOutcomeVm } from '@/types';
import {
  absent, byId, click, contains, countRenders, deferred, draft, locator, outcome, press, reads, renderPage, respond,
  select, settle, submission, typeInto,
} from './remote-task-board-fixture';

const review = reads.reviewLocalDelivery;
const save = reads.saveLocalDelivery;
const confirm = reads.confirmLocalDeliveryDefects;
const revoke = reads.revokeLocalDeliveryDefects;
const submit = reads.submitLocalDelivery;
const pending = reads.listLocalPendingSubmissions;

const BUG_A = '11111111-1111-4111-8111-111111111111';
const BUG_B = '22222222-2222-4222-8222-222222222222';
const defect = { ordinal: 0, title: 'Retry not handled', severity: 'critical' as const, foundStage: 'test' as const };
const stoppedAtUpload = {
  state: 'unknown' as const, step: 'upload' as const, field: 'report', detail: { code: 'delivery.upload_unknown', field: 'report' },
};
const runtimeOffline = { code: 'multica.runtime-offline', params: {} };
const failedResult = () => outcome({ conclusion: 'fail' });
// The board has no right workspace: a delivery file can be saved or opened remotely, not previewed.
const file = (field: string, name: string, extra: Partial<LocalDeliveryDraftVm['attachments'][number]> = {}) =>
  ({ field, name, bytes: 10, independent: false, ...extra });
const reportLink = 'https://m.example/files/report';
async function showDelivery(result: RemoteDeliveryOutcomeVm) {
  const category = result.submission.state === 'unknown' ? 'verify' : result.submission.state === 'failed' ? 'revise' : 'draft';
  pending.mockImplementation(async query => respond(query, query.category === category ? [submission('two', {
    revision: result.revision, missingResult: result.missingResult, resubmittable: result.resubmittable, step: undefined,
    ...result.submission, state: category === 'verify' ? 'unknown' : category === 'revise' ? 'failed' : 'none',
  })] : []));
  await renderPage();
  expect(byId('remote-task-two').contains(byId('local-pending-item-two'))).toBe(true);
}
/** A draft of task "two" at the revision its task row opens. */
const sheetDraft = (overrides: Partial<LocalDeliveryDraftVm> = {}): LocalDeliveryDraftVm => draft('two', { revision: 3, ...overrides });
const text = () => byId('remote-delivery-sheet').textContent ?? '';
const disabled = (id: string) => byId(id).matches(':disabled');
const value = (id: string) => (byId(id) as HTMLInputElement | HTMLTextAreaElement).value;
const defectInputs = (part: string) =>
  [...document.querySelectorAll<HTMLElement>(`[data-testid^="remote-delivery-defect-${part}-"]`)];
/** Lists task "two" with `result` and opens its delivery sheet the way `entry` does. */
async function openSheet(entry: 'review' | 'edit', result: RemoteDeliveryOutcomeVm = failedResult()) {
  await showDelivery(result);
  await click(byId(entry === 'edit' ? 'local-pending-edit-two' : 'local-pending-view-two'));
}

describe('remote delivery sheet', () => {
  it('opens at review from the task row, renders the draft and submits without confirmation when no defect is proposed', async () => {
    review.mockResolvedValue(sheetDraft({
      conclusion: 'fail', reason: 'Retry path fails', note: 'Please cover timeout',
      fields: [{ key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Refund retry missing' }],
      attachments: [{ field: 'report', name: 'evidence.png', bytes: 2048, independent: false }], bugIds: [BUG_A], bugIdCount: 1,
    }));
    submit.mockResolvedValue(sheetDraft({ conclusion: 'fail', submission: { state: 'accepted' } }));
    await showDelivery(failedResult());
    expect(byId('local-pending-view-two').textContent).toContain(i18n.t('remote.result.reviewAction'));

    await click(byId('local-pending-view-two'));
    expect(review).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    contains(text(), [i18n.t('remote.delivery.reviewTitle'), i18n.t('remote.pending.conclusionLabel'),
      i18n.t('remote.pending.conclusion.fail'), 'Summary', 'Refund retry missing', 'Retry path fails', 'Please cover timeout',
      'report', 'evidence.png', formatSize(2048), i18n.t('remote.pending.referencesLabel'), BUG_A]);
    expect(absent('remote-delivery-confirm')).toBe(true);
    expect(byId('remote-delivery-submit').textContent).toContain(i18n.t('remote.delivery.submit'));
    expect(disabled('remote-delivery-submit')).toBe(false);

    const pendingReads = pending.mock.calls.length;
    await click(byId('remote-delivery-submit'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    expect(absent('remote-delivery-sheet')).toBe(true);
    expect(absent('local-pending-item-two')).toBe(true);
    expect(pending.mock.calls.length).toBe(pendingReads);
    expect(absent('local-pending-view-two')).toBe(true);
  });

  it('requires whole-batch confirmation before submit and disables submit again after revoking', async () => {
    const proposing = { conclusion: 'fail' as const, reason: 'Why', defects: [defect] };
    review.mockResolvedValue(sheetDraft(proposing));
    confirm.mockResolvedValue(sheetDraft({ ...proposing, confirmed: true }));
    revoke.mockResolvedValue(sheetDraft(proposing));
    await openSheet('review');
    const confirmButton = () => byId('remote-delivery-confirm').textContent;
    contains(text(), [i18n.t('remote.delivery.confirmRequired'), i18n.t('remote.delivery.confirmDefects')]);
    expect(disabled('remote-delivery-submit')).toBe(true);
    await click(byId('remote-delivery-submit'));
    expect(submit).not.toHaveBeenCalled();

    await click(byId('remote-delivery-confirm'));
    expect(confirm).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    // The returned draft is the new review: nothing is read again.
    expect(review).toHaveBeenCalledTimes(1);
    expect(confirmButton()).toContain(i18n.t('remote.delivery.revokeDefects'));
    expect(text()).not.toContain(i18n.t('remote.delivery.confirmRequired'));
    expect(disabled('remote-delivery-submit')).toBe(false);

    await click(byId('remote-delivery-confirm'));
    expect(revoke).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    expect(confirmButton()).toContain(i18n.t('remote.delivery.confirmDefects'));
    expect(disabled('remote-delivery-submit')).toBe(true);
    // Closing the review never submits.
    await press(byId('remote-delivery-sheet'), 'Escape');
    expect(absent('remote-delivery-sheet')).toBe(true);
    expect(submit).not.toHaveBeenCalled();
    expect(byId('local-pending-item-two')).toBeTruthy();
  });

  it('edits from the task row, sends the full draft, returns to review with the saved revision and submits it', async () => {
    review.mockResolvedValue(sheetDraft({
      conclusion: 'fail', reason: 'Old reason', note: 'Old note', bugIds: [BUG_A], defects: [defect],
      fields: [
        { key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old summary' },
        { key: 'score', name: 'Score', kind: 'number', required: true, options: [], current: 3.5 },
        { key: 'status', kind: 'enum', required: true, options: ['ok', 'risky'], current: 'ok' },
        { key: 'material', name: 'Material', kind: 'file', required: false, options: [], current: 'local-material.bin', frozen: true },
      ],
    }));
    const saving = deferred<LocalDeliveryDraftVm>();
    save.mockReturnValueOnce(saving.promise);
    submit.mockResolvedValue(sheetDraft({ revision: 4, conclusion: 'fail', submission: { state: 'accepted' } }));
    await openSheet('edit');
    expect(review).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    expect(text()).toContain(i18n.t('remote.delivery.editTitle'));
    expect(byId('remote-delivery-conclusion-fail').getAttribute('aria-pressed')).toBe('true');
    expect([value('remote-delivery-field-summary'), value('remote-delivery-field-score'), value('remote-delivery-reason'),
      value('remote-delivery-note'), value('remote-delivery-bug-ids'), value(defectInputs('title')[0].dataset.testid!)])
      .toEqual(['Old summary', '3.5', 'Old reason', 'Old note', BUG_A, 'Retry not handled']);
    expect(byId('remote-delivery-field-status').textContent).toContain('ok');
    const locked = byId('remote-delivery-field-material');
    contains(locked.textContent, ['local-material.bin', i18n.t('remote.delivery.lockedField')]);
    expect(locked.querySelector('input, textarea')).toBeNull();
    // An unchanged draft cannot be saved.
    expect(byId('remote-delivery-no-changes').textContent).toContain(i18n.t('remote.delivery.noChanges'));
    expect(disabled('remote-delivery-save')).toBe(true);

    await typeInto(byId('remote-delivery-field-summary'), 'New summary');
    await typeInto(byId('remote-delivery-field-score'), '4.5');
    await select('remote-delivery-field-status', 'risky');
    await typeInto(byId('remote-delivery-note'), 'New note');
    await typeInto(byId('remote-delivery-reason'), 'New reason');
    await typeInto(defectInputs('title')[0], 'Edited bug');
    await select(defectInputs('severity')[0].dataset.testid!, i18n.t('remote.pending.defectSeverity.blocker'));
    await click(byId('remote-delivery-add-defect'));
    await typeInto(defectInputs('title')[1], 'Wrong bug');
    // Removing a row keeps the others: the first defect is still the edited one.
    await click(defectInputs('remove')[1]);
    expect(defectInputs('title').map(input => value(input.dataset.testid!))).toEqual(['Edited bug']);
    await click(byId('remote-delivery-add-defect'));
    await typeInto(defectInputs('title')[1], 'Timeout bug');
    await select(defectInputs('stage')[1].dataset.testid!, i18n.t('remote.pending.foundStage.production'));
    await typeInto(byId('remote-delivery-bug-ids'), `${BUG_A}\n${BUG_B},`);
    expect(absent('remote-delivery-no-changes')).toBe(true);
    expect(disabled('remote-delivery-save')).toBe(false);

    await click(byId('remote-delivery-save'));
    expect(save).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3, draft: {
      conclusion: 'fail',
      fields: { summary: 'New summary', score: 4.5, status: 'risky', material: 'local-material.bin' },
      reason: 'New reason', note: 'New note', bugIds: [BUG_A, BUG_B],
      defects: [
        { title: 'Edited bug', severity: 'blocker', foundStage: 'test' },
        { title: 'Timeout bug', severity: 'major', foundStage: 'production' },
      ],
    } });
    expect(disabled('remote-delivery-save')).toBe(true);
    expect(disabled('remote-delivery-back')).toBe(true);
    expect(byId('remote-delivery-save').textContent).toContain(i18n.t('remote.delivery.saving'));
    await click(byId('remote-delivery-save'));
    expect(save).toHaveBeenCalledTimes(1);

    await act(async () => saving.resolve(sheetDraft({ revision: 4, conclusion: 'fail', reason: 'New reason' })));
    expect(review).toHaveBeenCalledTimes(1);
    contains(text(), [i18n.t('remote.delivery.reviewTitle'), 'New reason']);
    await click(byId('remote-delivery-submit'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({ locator, revision: 4 });
    expect(absent('remote-delivery-sheet')).toBe(true);
    expect(absent('local-pending-item-two')).toBe(true);
  });

  it('does not offer fail on single-round tasks, and asks for required written output before saving', async () => {
    review.mockResolvedValue(sheetDraft({ canFail: false, requireOutput: true, conclusion: null, missingResult: true }));
    await openSheet('edit', outcome({ missingResult: true, conclusion: null }));
    expect(absent('remote-delivery-conclusion-fail')).toBe(true);
    await click(byId('remote-delivery-conclusion-pass'));
    expect(byId('remote-delivery-note').getAttribute('aria-required')).toBe('true');
    expect(disabled('remote-delivery-save')).toBe(true);
    await typeInto(byId('remote-delivery-note'), 'Verified');
    expect(disabled('remote-delivery-save')).toBe(false);
    expect(save).not.toHaveBeenCalled();
  });

  it('fills a missing draft with the same editor and submits after saving', async () => {
    review.mockResolvedValue(sheetDraft({
      revision: 1, conclusion: null, missingResult: true,
      fields: [{ key: 'summary', name: 'Summary', kind: 'text', required: true, options: [] }],
    }));
    save.mockResolvedValue(sheetDraft({ revision: 2, conclusion: 'pass' }));
    submit.mockResolvedValue(sheetDraft({ revision: 2, conclusion: 'pass', submission: { state: 'accepted' } }));
    await showDelivery(outcome({ revision: 1, conclusion: null, missingResult: true }));
    // The editor takes the place of the old supplement entry; there is nothing to review yet.
    expect(byId('local-pending-item-two').textContent).toContain(i18n.t('remote.queue.resultMissing'));
    expect(absent('local-pending-view-two')).toBe(true);

    await click(byId('local-pending-edit-two'));
    expect(review).toHaveBeenCalledExactlyOnceWith({ locator, revision: 1 });
    expect(byId('remote-delivery-conclusion-pass').getAttribute('aria-pressed')).toBe('false');
    expect(text()).toContain(i18n.t('remote.delivery.conclusionRequired'));
    await click(byId('remote-delivery-conclusion-pass'));
    expect(disabled('remote-delivery-save')).toBe(true);
    await typeInto(byId('remote-delivery-field-summary'), 'Refund retry verified');
    expect(disabled('remote-delivery-save')).toBe(false);
    await click(byId('remote-delivery-save'));
    expect(save.mock.calls[0][0]).toEqual({
      locator, revision: 1, draft: { conclusion: 'pass', fields: { summary: 'Refund retry verified' } },
    });
    await act(async () => {});
    expect(text()).toContain(i18n.t('remote.pending.conclusion.pass'));
    await click(byId('remote-delivery-submit'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({ locator, revision: 2 });
    expect(absent('local-pending-item-two')).toBe(true);
  });

  it('shows where an unknown draft stopped and what it created, read-only: no entry edits, confirms or resubmits it', async () => {
    const proposals = [defect, { ...defect, ordinal: 1, title: 'Timeout bug' }];
    const stopped: Partial<LocalDeliveryDraftVm> = {
      conclusion: 'fail', reason: 'Why', defects: proposals, resubmittable: false, submission: stoppedAtUpload,
      attachments: [file('report', 'report.md', { markdownUrl: reportLink })],
      created: [{ kind: 'defect', ordinal: 0, title: 'Retry not handled' }, { kind: 'upload', field: 'log' }],
    };
    review.mockResolvedValue(sheetDraft(stopped));
    reads.pickSaveDestination.mockResolvedValue('D:/out/report.md');
    reads.exportLocalDeliveryFile.mockResolvedValue(undefined);
    const result = outcome({ conclusion: 'fail', resubmittable: false, submission: stoppedAtUpload });
    await showDelivery(result);
    contains(byId('local-pending-item-two').textContent, [i18n.t('remote.pending.tab.verify'),
      i18n.t('errors.delivery.upload_unknown', { field: 'report' })]);
    expect(absent('local-pending-edit-two')).toBe(true);
    expect(byId('local-pending-view-two').textContent).toContain(i18n.t('remote.pending.view'));

    await click(byId('local-pending-view-two'));
    contains(text(), [i18n.t('remote.pending.state.unknown'), `${i18n.t('remote.pending.step.upload')} (report)`,
      i18n.t('remote.delivery.factUploaded', { field: 'log' }),
      i18n.t('remote.delivery.factCreated', { ordinal: 1, title: 'Retry not handled' })]);
    expect(byId('remote-delivery-may-duplicate').textContent).toContain(i18n.t('remote.delivery.mayDuplicate'));
    // Only the proposal that nothing matches is announced as a new defect.
    expect(absent('remote-delivery-defect-create-0')).toBe(true);
    expect(byId('remote-delivery-defect-create-1').textContent).toContain(i18n.t('remote.delivery.willCreate'));
    // An unknown outcome is never sent again: the review offers no way to change or send the draft.
    for (const id of ['remote-delivery-edit', 'remote-delivery-confirm', 'remote-delivery-submit']) expect(absent(id), id).toBe(true);
    expect(text()).not.toContain(i18n.t('remote.delivery.confirmRequired'));
    expect(byId('remote-delivery-read-only').textContent).toContain(i18n.t('remote.delivery.readOnly'));
    // Reading its files is all that is left, and it still works.
    await click(byId('remote-delivery-file-report-remote'));
    expect(reads.openExternalUrl).toHaveBeenCalledExactlyOnceWith(reportLink);
    await click(byId('remote-delivery-file-report-save'));
    expect(reads.exportLocalDeliveryFile).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3, field: 'report', destination: 'D:/out/report.md' });
    expect(submit).not.toHaveBeenCalled();
    expect(confirm).not.toHaveBeenCalled();
    expect(save).not.toHaveBeenCalled();
  });

  it.each(['delivery.released', 'delivery.remote_ended'])(
    'explains a delivery stopped by %s where it stopped, instead of asking for a duplicate check', async (code) => {
    const ended = { state: 'unknown' as const, step: 'upload' as const, field: 'report', detail: { code } };
    review.mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Why', resubmittable: false, submission: ended }));
    await showDelivery(outcome({ conclusion: 'fail', resubmittable: false, submission: ended }));
    contains(byId('local-pending-item-two').textContent, [i18n.t('remote.pending.tab.verify'), i18n.t(`errors.${code}`)]);

    await click(byId('local-pending-view-two'));
    contains(text(), [i18n.t('remote.pending.state.unknown'), `${i18n.t('remote.pending.step.upload')} (report)`, i18n.t(`errors.${code}`)]);
    expect(text()).not.toContain(i18n.t('remote.delivery.mayDuplicate'));
    expect(absent('remote-delivery-may-duplicate')).toBe(true);
    for (const id of ['remote-delivery-edit', 'remote-delivery-submit']) expect(absent(id), id).toBe(true);
    expect(byId('remote-delivery-read-only').textContent).toContain(i18n.t('remote.delivery.readOnly'));
  });

  it('offers only the review for a result the desktop no longer takes a submission for', async () => {
    review.mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Why', defects: [defect], resubmittable: false,
      attachments: [file('report', 'report.md', { markdownUrl: reportLink })] }));
    reads.pickSaveDestination.mockResolvedValue('D:/out/report.md');
    reads.exportLocalDeliveryFile.mockResolvedValue(undefined);
    await openSheet('edit');
    // The edit entry has nothing to edit: it lands on the review, which keeps the whole draft to read.
    expect(text()).toContain(i18n.t('remote.delivery.reviewTitle'));
    for (const id of ['remote-delivery-edit', 'remote-delivery-confirm', 'remote-delivery-submit', 'remote-delivery-save']) {
      expect(absent(id), id).toBe(true);
    }
    contains(text(), [i18n.t('remote.delivery.readOnly'), 'Retry not handled', 'report.md', formatSize(10)]);
    expect(text()).not.toContain(i18n.t('remote.delivery.confirmRequired'));
    // The files stay readable: the remote link and a copy to keep.
    await click(byId('remote-delivery-file-report-remote'));
    expect(reads.openExternalUrl).toHaveBeenCalledExactlyOnceWith(reportLink);
    await click(byId('remote-delivery-file-report-save'));
    expect(reads.exportLocalDeliveryFile).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3, field: 'report', destination: 'D:/out/report.md' });
    expect(submit).not.toHaveBeenCalled();
    expect(save).not.toHaveBeenCalled();
    expect(confirm).not.toHaveBeenCalled();
    // The entry still opens the review; nothing was written for it.
    expect(review).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
  });

  it('shows the refusal of a submission the desktop no longer takes, and what the submission became', async () => {
    const released = { state: 'unknown' as const, step: 'conclusion' as const, detail: { code: 'delivery.released' } };
    review.mockResolvedValueOnce(sheetDraft({ conclusion: 'fail', reason: 'Why' }))
      .mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Why', resubmittable: false, submission: released }));
    submit.mockRejectedValueOnce({ code: 'delivery.not_resubmittable', params: {} });
    await openSheet('review');
    expect(disabled('remote-delivery-submit')).toBe(false);
    await click(byId('remote-delivery-submit'));
    expect(submit).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    // The reread shows the settled submission and the refusal where the submit was; no entry is left to send it again.
    contains(byId('remote-delivery-error').textContent, [i18n.t('errors.delivery.not_resubmittable')]);
    contains(text(), [i18n.t('errors.delivery.released'), i18n.t('remote.delivery.readOnly')]);
    expect(absent('remote-delivery-submit')).toBe(true);
    expect(absent('remote-delivery-edit')).toBe(true);
    // The entry learns the settled submission without reading its lists again.
    const pendingReads = pending.mock.calls.length;
    await press(byId('remote-delivery-sheet'), 'Escape');
    contains(byId('local-pending-item-two').textContent, [i18n.t('remote.pending.tab.verify'), i18n.t('errors.delivery.released')]);
    expect(absent('local-pending-edit-two')).toBe(true);
    expect(pending.mock.calls.length).toBe(pendingReads);
  });

  it('keeps a failed result the desktop would not take again read-only on its row', async () => {
    const ended = { state: 'failed' as const, step: 'verify' as const, detail: { code: 'delivery.remote_ended' } };
    review.mockResolvedValueOnce(sheetDraft({ conclusion: 'fail', reason: 'Why' }))
      .mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Why', resubmittable: false, submission: ended }));
    submit.mockRejectedValueOnce({ code: 'delivery.not_resubmittable', params: {} });
    await openSheet('review');
    expect(byId('local-pending-edit-two')).toBeTruthy();
    await click(byId('remote-delivery-submit'));
    await press(byId('remote-delivery-sheet'), 'Escape');
    // The row moved to "to revise" with what the desktop now says about it: nothing to edit, only to view.
    contains(byId('local-pending-item-two').textContent, [i18n.t('remote.pending.tab.revise'), i18n.t('errors.delivery.remote_ended')]);
    expect(absent('local-pending-edit-two')).toBe(true);
    expect(byId('local-pending-view-two').textContent).toContain(i18n.t('remote.pending.view'));
    expect(submit).toHaveBeenCalledTimes(1);
  });

  it('shows the defect description in the review and sends it back unchanged when the editor saves', async () => {
    const description = '1. Retry the refund twice.\n2. The balance drops twice.';
    review.mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Why', defects: [{ ...defect, description }] }));
    save.mockResolvedValue(sheetDraft({ revision: 4, conclusion: 'fail', reason: 'Why', defects: [{ ...defect, description, severity: 'major' }] }));
    await openSheet('review');
    expect(byId('remote-delivery-defect-description-0').textContent).toBe(description);
    await click(byId('remote-delivery-edit'));
    const shown = () => [...document.querySelectorAll<HTMLElement>('[data-testid^="remote-delivery-defect-description-"]')];
    expect(shown().map(node => node.textContent)).toEqual([description]);
    expect(shown()[0].querySelector('input, textarea')).toBeNull();
    // Only the severity is edited; the description goes back as it was stored.
    await select(defectInputs('severity')[0].dataset.testid!, i18n.t('remote.pending.defectSeverity.major'));
    expect(disabled('remote-delivery-save')).toBe(false);
    await click(byId('remote-delivery-save'));
    expect(save.mock.calls[0][0]).toMatchObject({ revision: 3, draft: { defects: [
      { title: 'Retry not handled', severity: 'major', foundStage: 'test', description },
    ] } });
    await act(async () => {});
    // The saved draft is shown again as the review, description included.
    expect(byId('remote-delivery-defect-description-0').textContent).toBe(description);
  });

  it('disables every write entry and explains why when the draft is not writable', async () => {
    review.mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Why', defects: [defect], writable: false }));
    await openSheet('edit');
    // An edit entry lands on the review of a draft that cannot be written.
    expect(text()).toContain(i18n.t('remote.delivery.reviewTitle'));
    for (const id of ['remote-delivery-edit', 'remote-delivery-confirm', 'remote-delivery-submit']) {
      expect(disabled(id), id).toBe(true);
      await click(byId(id));
    }
    expect(submit).not.toHaveBeenCalled();
    expect(confirm).not.toHaveBeenCalled();
    expect(byId('remote-delivery-read-only').textContent).toContain(i18n.t('remote.delivery.readOnly'));
    // Nothing can be confirmed either, so the draft is not waiting for a confirmation.
    expect(text()).not.toContain(i18n.t('remote.delivery.confirmRequired'));
    expect(absent('remote-delivery-save')).toBe(true);
  });

  it('submits once under repeated clicks and keeps the entries for a failed result', async () => {
    const sending = deferred<LocalDeliveryDraftVm>();
    review.mockResolvedValue(sheetDraft());
    submit.mockReturnValueOnce(sending.promise);
    await openSheet('review', outcome());
    await click(byId('remote-delivery-submit'));
    expect(submit).toHaveBeenCalledTimes(1);
    expect(disabled('remote-delivery-submit')).toBe(true);
    expect(disabled('remote-delivery-edit')).toBe(true);
    expect(byId('remote-delivery-submit').textContent).toContain(i18n.t('remote.delivery.submitting'));
    await click(byId('remote-delivery-submit'));
    // A write in flight keeps the sheet open.
    await press(byId('remote-delivery-sheet'), 'Escape');
    expect(submit).toHaveBeenCalledTimes(1);
    expect(absent('remote-delivery-sheet')).toBe(false);

    await act(async () => sending.resolve(sheetDraft({
      submission: { state: 'failed', step: 'verify', detail: { code: 'delivery.verification.unverified' } },
    })));
    expect(absent('remote-delivery-sheet')).toBe(true);
    contains(byId('local-pending-item-two').textContent, [i18n.t('remote.pending.tab.revise'),
      i18n.t('errors.delivery.verification.unverified')]);
    expect(absent('local-pending-edit-two')).toBe(false);
    expect(absent('local-pending-view-two')).toBe(false);
  });

  it.each<[string, boolean]>([
    ['delivery.verification.unverified', true],
    ['delivery.confirmation_required', false],
  ])('hands the reread draft back to the entry after a submit fails with %s', async (code, reported) => {
    const saved = sheetDraft({ revision: 4, conclusion: 'fail', reason: 'Edited' });
    const stopped: LocalDeliveryDraftVm = { ...saved, submission: {
      state: 'failed', step: 'verify', detail: { code: 'delivery.verification.unverified' },
    } };
    review.mockResolvedValueOnce(sheetDraft({ conclusion: 'fail', reason: 'Old' })).mockResolvedValue(stopped);
    save.mockResolvedValue(saved);
    submit.mockRejectedValue({ code, params: {} });
    await openSheet('edit');
    await typeInto(byId('remote-delivery-reason'), 'Edited');
    await click(byId('remote-delivery-save'));
    const boardReads = reads.getRemoteTaskBoard.mock.calls.length;
    await click(byId('remote-delivery-submit'));
    // The reread names the saved revision, not the one the sheet was opened with.
    expect(review.mock.calls[1][0]).toEqual({ locator, revision: 4 });
    expect(text()).toContain(i18n.t('remote.pending.state.failed'));
    expect(absent('remote-delivery-error')).toBe(!reported);
    await press(byId('remote-delivery-sheet'), 'Escape');
    // The entry shows the settled submission once the sheet is gone, without re-reading the board.
    contains(byId('local-pending-item-two').textContent, [i18n.t('remote.pending.tab.revise'),
      i18n.t('errors.delivery.verification.unverified')]);
    expect(reads.getRemoteTaskBoard.mock.calls.length).toBe(boardReads);
  });

  it.each(['read', 'save', 'submit'])('retires the old sheet on runtime loss during %s and rechecks the board', async operation => {
    const current = sheetDraft({ reason: 'Sensitive draft', conclusion: 'fail' });
    review.mockResolvedValue(current);
    if (operation === 'read') review.mockRejectedValueOnce(runtimeOffline);
    save.mockRejectedValueOnce(runtimeOffline);
    submit.mockRejectedValueOnce(runtimeOffline);
    await openSheet(operation === 'save' ? 'edit' : 'review');
    if (operation === 'save') {
      await typeInto(byId('remote-delivery-reason'), 'Changed');
      await click(byId('remote-delivery-save'));
    } else if (operation === 'submit') await click(byId('remote-delivery-submit'));
    expect(absent('remote-delivery-sheet')).toBe(true);
    expect(absent('local-pending-item-two')).toBe(true);
    expect(document.body.textContent).not.toContain('Sensitive draft');
    expect(byId('remote-board-retry')).toBeTruthy();
    pending.mockImplementation(async query => respond(query, []));
    await click(byId('remote-board-retry'));
    expect(byId('remote-task-two')).toBeTruthy();
    expect(pending).toHaveBeenCalledTimes(6);
    expect(absent('local-pending-item-two')).toBe(true);
  });

  it('settles on local delivery read/write failure and retries in the current registration', async () => {
    const refusal = { code: 'delivery.authority_unavailable', params: {} };
    pending.mockImplementation(async query => respond(query, query.category === 'revise'
      ? [submission('row', { state: 'failed', step: 'upload', field: 'report', resubmittable: true })] : []));
    review.mockRejectedValueOnce(refusal).mockResolvedValue(draft('row', { conclusion: 'fail', reason: 'Why' }));
    const offlineText = i18n.t('errors.delivery.authority_unavailable');
    await renderPage();
    await click(byId('local-pending-view-row'));
    contains(text(), [i18n.t('remote.delivery.reviewFailed'), offlineText]);
    expect(text()).not.toContain(i18n.t('remote.delivery.loading'));
    await click(byId('remote-delivery-retry'));
    expect(review.mock.calls[1][0]).toEqual(review.mock.calls[0][0]);

    submit.mockRejectedValueOnce(refusal);
    save.mockRejectedValueOnce(refusal);
    await click(byId('remote-delivery-submit'));
    contains(byId('remote-delivery-error').textContent, [offlineText]);
    expect(byId('remote-delivery-submit').textContent).not.toContain(i18n.t('remote.delivery.submitting'));
    await press(byId('remote-delivery-sheet'), 'Escape');
    expect(absent('remote-delivery-sheet')).toBe(true);

    await act(async () => {});
    await click(byId('local-pending-edit-row'));
    await typeInto(byId('remote-delivery-reason'), 'Changed');
    await click(byId('remote-delivery-save'));
    contains(byId('remote-delivery-error').textContent, [offlineText]);
    expect(byId('remote-delivery-save').textContent).not.toContain(i18n.t('remote.delivery.saving'));
    expect(disabled('remote-delivery-back')).toBe(false);
    await press(byId('remote-delivery-sheet'), 'Escape');
    expect(absent('remote-delivery-sheet')).toBe(true);
  });

  it('keeps the review draft and scroll position when returning from the editor without saving', async () => {
    review.mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Keep me' }));
    await openSheet('review');
    const readsBefore = review.mock.calls.length;
    byId('remote-delivery-scroll').scrollTop = 160;
    await click(byId('remote-delivery-edit'));
    await typeInto(byId('remote-delivery-reason'), 'Discarded');
    expect(disabled('remote-delivery-save')).toBe(false);
    await click(byId('remote-delivery-back'));
    // The review layer is the same draft, kept by the sheet and not read again.
    contains(text(), [i18n.t('remote.delivery.reviewTitle'), 'Keep me']);
    expect(text()).not.toContain('Discarded');
    expect(review.mock.calls.length).toBe(readsBefore);
    expect(byId('remote-delivery-scroll').scrollTop).toBe(160);
    expect(save).not.toHaveBeenCalled();
  });

  it('reloads on conflict, reports a replaced draft as stale and shows localized failures with retry', async () => {
    const server = sheetDraft({ conclusion: 'fail', reason: 'Server reason' });
    const conflict = { code: 'delivery.conflict', params: {} };
    review.mockRejectedValueOnce({ code: 'multica.network-failed', params: { message: 'offline' } }).mockResolvedValue(server);
    save.mockRejectedValue(conflict);
    await openSheet('edit');
    contains(text(), [i18n.t('remote.delivery.reviewFailed'), i18n.t('errors.multica.network-failed', { message: 'offline' })]);
    expect(absent('remote-delivery-save')).toBe(true);
    await click(byId('remote-delivery-retry'));
    expect(review.mock.calls[1][0]).toEqual(review.mock.calls[0][0]);
    expect(value('remote-delivery-reason')).toBe('Server reason');

    // A conflicting save rereads the draft: the stale editor gives way while the read is out...
    const reread = deferred<LocalDeliveryDraftVm>();
    review.mockReturnValueOnce(reread.promise);
    await typeInto(byId('remote-delivery-reason'), 'Local change');
    await click(byId('remote-delivery-save'));
    expect(save.mock.calls[0][0]).toMatchObject({ locator, revision: 3, draft: { reason: 'Local change' } });
    expect(review.mock.calls[2][0]).toEqual(review.mock.calls[0][0]);
    expect(text()).toContain(i18n.t('remote.delivery.loading'));
    expect(absent('remote-delivery-save')).toBe(true);
    // ...and comes back with the server's draft, not the discarded input and without an error.
    await act(async () => reread.resolve(server));
    expect(value('remote-delivery-reason')).toBe('Server reason');
    expect(absent('remote-delivery-error')).toBe(true);

    // A draft replaced once more meanwhile is stale: the result loses its entries.
    const readsBeforeStale = pending.mock.calls.length;
    pending.mockImplementation(async query => respond(query, []));
    review.mockRejectedValueOnce(conflict);
    await typeInto(byId('remote-delivery-reason'), 'Second change');
    await click(byId('remote-delivery-save'));
    expect(review.mock.calls.length).toBe(4);
    expect(absent('remote-delivery-sheet')).toBe(true);
    expect(pending.mock.calls.length).toBe(readsBeforeStale + 3);
    expect(absent('local-pending-edit-two')).toBe(true);
    expect(absent('local-pending-view-two')).toBe(true);
  });

  it('typing in the editor renders no board row, group header or pending section', async () => {
    const renders = countRenders();
    review.mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Why', defects: [defect] }));
    await openSheet('edit');
    await settle();
    const before = { ...renders };
    await typeInto(byId('remote-delivery-reason'), 'Typed');
    await typeInto(byId('remote-delivery-reason'), 'Typed reason');
    await typeInto(defectInputs('title')[0], 'x');
    expect(value('remote-delivery-reason')).toBe('Typed reason');
    expect(renders).toEqual(before);
  });

  it('ignores a late read after the sheet closed', async () => {
    const late = deferred<LocalDeliveryDraftVm>();
    review.mockReturnValueOnce(late.promise).mockResolvedValue(sheetDraft({ conclusion: 'fail', reason: 'Fresh draft' }));
    await openSheet('review');
    expect(text()).toContain(i18n.t('remote.delivery.loading'));
    await press(byId('remote-delivery-sheet'), 'Escape');
    expect(absent('remote-delivery-sheet')).toBe(true);
    // Reopening reads again; the answer to the closed sheet never shows.
    await click(byId('local-pending-view-two'));
    expect(text()).toContain('Fresh draft');
    await act(async () => late.resolve(sheetDraft({ conclusion: 'fail', reason: 'Late secret' })));
    expect(text()).toContain('Fresh draft');
    expect(document.body.textContent).not.toContain('Late secret');
  });

  it('saves a delivery file and opens its remote link from the board without offering a preview', async () => {
    review.mockResolvedValue(sheetDraft({ attachments: [file('report', 'report.md', { markdownUrl: reportLink }), file('evidence', 'evidence.png', { bytes: 2048 })] }));
    reads.pickSaveDestination.mockResolvedValue('D:/out/report.md');
    reads.exportLocalDeliveryFile.mockResolvedValue(undefined);
    await openSheet('review');
    contains(text(), ['report', 'report.md', formatSize(10), 'evidence.png', formatSize(2048)]);
    expect(absent('remote-delivery-file-report-preview')).toBe(true);
    expect(absent('remote-delivery-file-evidence-preview')).toBe(true);
    await click(byId('remote-delivery-file-report-remote'));
    expect(reads.openExternalUrl).toHaveBeenCalledExactlyOnceWith(reportLink);
    expect(absent('remote-delivery-file-evidence-remote')).toBe(true);
    await click(byId('remote-delivery-file-report-save'));
    expect(reads.pickSaveDestination).toHaveBeenCalledExactlyOnceWith('report.md');
    expect(reads.exportLocalDeliveryFile).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3, field: 'report', destination: 'D:/out/report.md' });
    expect(absent('remote-delivery-file-evidence-save')).toBe(false);
  });

  it('exports one file at a time, stays silent when the save dialog is cancelled and shows a failed export where it happened', async () => {
    review.mockResolvedValue(sheetDraft({ attachments: [file('report', 'report.md')] }));
    const exporting = deferred<void>();
    reads.pickSaveDestination.mockResolvedValue('D:/out/report.md');
    reads.exportLocalDeliveryFile.mockReturnValueOnce(exporting.promise).mockRejectedValueOnce({ code: 'delivery.io', params: {} });
    await openSheet('review');
    await click(byId('remote-delivery-file-report-save'));
    expect(disabled('remote-delivery-file-report-save')).toBe(true);
    expect(byId('remote-delivery-file-report-save').textContent).toContain(i18n.t('remote.delivery.savingFile'));
    await click(byId('remote-delivery-file-report-save'));
    expect(reads.exportLocalDeliveryFile).toHaveBeenCalledTimes(1);
    await act(async () => exporting.resolve());
    expect(disabled('remote-delivery-file-report-save')).toBe(false);
    expect(text()).not.toContain(i18n.t('errors.delivery.io'));
    await click(byId('remote-delivery-file-report-save'));
    expect(text()).toContain(i18n.t('errors.delivery.io'));
    expect(disabled('remote-delivery-file-report-save')).toBe(false);
    reads.pickSaveDestination.mockResolvedValueOnce(null);
    await click(byId('remote-delivery-file-report-save'));
    expect(reads.exportLocalDeliveryFile).toHaveBeenCalledTimes(2);
    expect(text()).not.toContain(i18n.t('errors.delivery.io'));
  });

  it('keeps only the remote link once the submission was accepted and the local copy is gone', async () => {
    review.mockResolvedValue(sheetDraft({ resubmittable: false, submission: { state: 'accepted' }, attachments: [file('report', 'report.md', { markdownUrl: reportLink })] }));
    reads.exportLocalDeliveryFile.mockResolvedValue(undefined);
    await openSheet('review', outcome({ resubmittable: false, submission: { state: 'accepted' } }));
    contains(text(), [i18n.t('remote.pending.state.accepted'), 'report.md', formatSize(10)]);
    // An accepted result is a record: nothing is left to edit or submit.
    for (const id of ['remote-delivery-edit', 'remote-delivery-submit']) expect(absent(id), id).toBe(true);
    expect(absent('remote-delivery-file-report-preview')).toBe(true);
    expect(absent('remote-delivery-file-report-save')).toBe(true);
    await click(byId('remote-delivery-file-report-remote'));
    expect(reads.openExternalUrl).toHaveBeenCalledExactlyOnceWith(reportLink);
    expect(reads.pickSaveDestination).not.toHaveBeenCalled();
    expect(reads.exportLocalDeliveryFile).not.toHaveBeenCalled();
  });

  it('lists a file no field references by name and size only, next to a field file that keeps its field', async () => {
    review.mockResolvedValue(sheetDraft({ attachments: [file('report', 'report.md'), file('notes.txt', 'notes.txt', { independent: true, bytes: 32 })] }));
    await openSheet('review');
    const row = (id: string) => byId(id).closest('li')!;
    // The field file names its field first; the independent file has none, so its name is not repeated.
    expect([...row('remote-delivery-file-report-save').firstElementChild!.children].map(node => node.textContent))
      .toEqual(['report', 'report.md', formatSize(10), i18n.t('remote.delivery.saveFileAs')]);
    expect([...row('remote-delivery-file-notes.txt-save').firstElementChild!.children].map(node => node.textContent))
      .toEqual(['notes.txt', formatSize(32), i18n.t('remote.delivery.saveFileAs')]);
    // Both are addressed the way the desktop lists them, the independent one by its name.
    reads.pickSaveDestination.mockResolvedValue('D:/out/notes.txt');
    reads.exportLocalDeliveryFile.mockResolvedValue(undefined);
    await click(byId('remote-delivery-file-notes.txt-save'));
    expect(reads.exportLocalDeliveryFile).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3, field: 'notes.txt', destination: 'D:/out/notes.txt' });
  });
});
