/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import type { LocalDeliveryDraftVm } from '@/types';
import { absent, byId, click, contains, deferred, draft, locator, reads } from './remote-task-board-fixture';
import { RemoteDeliverySheet } from '@/components/conversation/RemoteDeliverySheet';

vi.mock('@/components/workspace/files/ReadonlyTextWorkspaceViewer', () => ({
  ReadonlyTextWorkspaceViewer: ({ value }: { value: string }) => <div>{value}</div>,
}));

const review = reads.reviewLocalDelivery;
const submit = reads.submitLocalDelivery;
const defect = { ordinal: 0, title: 'Retry not handled', severity: 'critical' as const, foundStage: 'test' as const };
const stoppedAtUpload = {
  state: 'unknown' as const, step: 'upload' as const, field: 'report', detail: { code: 'delivery.upload_unknown', field: 'report' },
};
const file = (field: string, name: string, extra: Partial<LocalDeliveryDraftVm['attachments'][number]> = {}) =>
  ({ field, name, bytes: 10, independent: false, ...extra });
const reportLink = 'https://m.example/files/report';
const sheetDraft = (overrides: Partial<LocalDeliveryDraftVm> = {}): LocalDeliveryDraftVm => draft('two', { revision: 3, ...overrides });
const text = () => byId('remote-delivery-sheet').textContent ?? '';
const disabled = (id: string) => byId(id).matches(':disabled');
let root: Root;
let host: HTMLDivElement;
const onClose = vi.fn();
const onStale = vi.fn();
async function openSheet(readOnly = false) {
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await updateReadOnly(readOnly);
}
async function updateReadOnly(readOnly: boolean) {
  await act(async () => root.render(<RemoteDeliverySheet locator={locator} revision={3} onClose={onClose}
    readOnly={readOnly} onStale={onStale} />));
}
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
});

describe('remote delivery sheet', () => {
  it('presents one result with defect evidence and submits the displayed revision once', async () => {
    review.mockResolvedValue(sheetDraft({ conclusion: 'fail', note: 'See attached evidence', reason: 'Failures',
      fields: [{ key: 'count', kind: 'number', current: 3 }], defects: [{ ...defect, description: 'How to reproduce' }],
      attachments: [file('report', 'report.md')], bugIds: ['existing-id'], bugIdCount: 1 }));
    const writing = deferred<LocalDeliveryDraftVm>();
    submit.mockReturnValueOnce(writing.promise);
    await openSheet();
    expect(review).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    contains(text(), [i18n.t('remote.pending.conclusion.fail'), 'See attached evidence', 'Failures', 'count', '3', 'existing-id',
      'report.md', 'Retry not handled', 'How to reproduce', i18n.t('remote.pending.foundStage.test')]);
    expect(byId('remote-delivery-scroll').classList.contains('overflow-y-auto')).toBe(true);
    expect(byId('remote-delivery-scroll').contains(byId('remote-delivery-submit'))).toBe(false);
    for (const action of ['edit', 'confirm', 'revoke']) expect(absent('remote-delivery-' + action)).toBe(true);
    expect(byId('remote-delivery-sheet').querySelector('input,textarea')).toBeNull();
    await act(async () => { byId('remote-delivery-submit').click(); byId('remote-delivery-submit').click(); });
    expect(submit).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    expect(disabled('remote-delivery-submit')).toBe(true);
    expect(disabled('remote-delivery-file-report-save')).toBe(true);
    expect(text()).toContain(i18n.t('remote.delivery.submitting'));
    await act(async () => writing.resolve(sheetDraft({ submission: { state: 'accepted' }, resubmittable: false })));
    expect(onClose).toHaveBeenCalledOnce();
  });

  it('disables a stale result without hiding it', async () => {
    review.mockResolvedValue(sheetDraft({ staleAfterChange: true, note: 'Previous result', resubmittable: false }));
    await openSheet();
    contains(text(), ['Previous result', i18n.t('errors.delivery.stale_after_change')]);
    expect(disabled('remote-delivery-submit')).toBe(true);
    await click(byId('remote-delivery-submit'));
    expect(submit).not.toHaveBeenCalled();
  });

  it('blocks a still-open result when the run cannot submit', async () => {
    review.mockResolvedValue(sheetDraft());
    await openSheet(true);
    expect(absent('remote-delivery-submit')).toBe(true);
  });

  it('refreshes same-revision permission after a follow-up without overwriting an active submission', async () => {
    review.mockResolvedValueOnce(sheetDraft({ resubmittable: false, note: 'Same result' })).mockResolvedValueOnce(sheetDraft());
    await openSheet(true);
    expect(text()).toContain('Same result');
    expect(absent('remote-delivery-submit')).toBe(true);
    await updateReadOnly(false);
    expect(review).toHaveBeenCalledTimes(2);
    expect(disabled('remote-delivery-submit')).toBe(false);
    const writing = deferred<LocalDeliveryDraftVm>();
    submit.mockReturnValueOnce(writing.promise);
    await click(byId('remote-delivery-submit'));
    await updateReadOnly(true);
    await updateReadOnly(false);
    expect(review).toHaveBeenCalledTimes(2);
    expect(disabled('remote-delivery-submit')).toBe(true);
    await act(async () => writing.resolve(sheetDraft({ submission: { state: 'accepted' }, resubmittable: false })));
    expect(onClose).toHaveBeenCalledOnce();
  });

  it('queues one same-revision permission refresh behind a pending initial read', async () => {
    const first = deferred<LocalDeliveryDraftVm>();
    review.mockReturnValueOnce(first.promise).mockResolvedValueOnce(sheetDraft());
    await openSheet(true);
    await updateReadOnly(false);
    await updateReadOnly(false);
    expect(review).toHaveBeenCalledTimes(1);
    await act(async () => first.resolve(sheetDraft({ resubmittable: false })));
    expect(review).toHaveBeenCalledTimes(2);
    expect(disabled('remote-delivery-submit')).toBe(false);
  });

  it('reads the actual stop after a rejected submission and cannot replay partial side effects', async () => {
    review.mockResolvedValueOnce(sheetDraft()).mockResolvedValueOnce(sheetDraft({ submission: stoppedAtUpload,
      resubmittable: false, created: [{ kind: 'upload', field: 'other' }, { kind: 'defect', ordinal: 0, title: 'Created bug' }] }));
    submit.mockRejectedValueOnce({ code: 'delivery.interrupted', params: {} });
    await openSheet();
    await click(byId('remote-delivery-submit'));
    expect(review).toHaveBeenCalledTimes(2);
    contains(text(), [i18n.t('remote.pending.step.upload'), 'report', 'other', 'Created bug', i18n.t('remote.queue.resultUnknown')]);
    expect(absent('remote-delivery-submit')).toBe(true);
  });

  it('handles failed reads and replaces a conflicting result rather than submitting an old version', async () => {
    const load = deferred<LocalDeliveryDraftVm>();
    review.mockReturnValueOnce(load.promise).mockResolvedValueOnce(sheetDraft()).mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await openSheet();
    expect(text()).toContain(i18n.t('remote.delivery.loading'));
    await act(async () => load.reject({ code: 'delivery.io', params: {} }));
    expect(text()).toContain(i18n.t('errors.delivery.io'));
    await click(byId('remote-delivery-retry'));
    submit.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await click(byId('remote-delivery-submit'));
    expect(onStale).toHaveBeenCalledOnce();
    expect(review).toHaveBeenCalledTimes(3);
  });

  it('previews on demand in the same sheet without a workspace, then returns to save or open the remote link', async () => {
    review.mockResolvedValue(sheetDraft({ attachments: [file('report', 'report.md', { markdownUrl: reportLink }), file('evidence', 'evidence.png', { bytes: 2048 })] }));
    reads.pickSaveDestination.mockResolvedValue('D:/out/report.md');
    reads.exportLocalDeliveryFile.mockResolvedValue(undefined);
    await openSheet();
    contains(text(), ['report', 'report.md', formatSize(10), 'evidence.png', formatSize(2048)]);
    expect(reads.readLocalDeliveryFile).not.toHaveBeenCalled();
    reads.readLocalDeliveryFile.mockResolvedValue({ title: 'report.md', kind: 'remote-delivery-file', content: 'Report body', metadata: { encoding: 'text' } });
    const scroll = byId('remote-delivery-scroll');
    await click(byId('remote-delivery-file-report-preview'));
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(reads.readLocalDeliveryFile).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3, field: 'report' });
    expect(document.querySelectorAll('[role="dialog"]')).toHaveLength(1);
    expect(text()).toContain('Report body');
    await click(byId('remote-delivery-preview-back'));
    expect(byId('remote-delivery-scroll')).toBe(scroll);
    expect(review).toHaveBeenCalledTimes(1);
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
    await openSheet();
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
    await openSheet();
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
    await openSheet();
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
