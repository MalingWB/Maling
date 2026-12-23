/** @vitest-environment jsdom */
import { act } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import type {
  ConversationWorkspaceVm, LocalDeliveryEditReviewVm, LocalDeliveryEditResultVm,
  RemoteDeliveryOutcomeVm, RemoteQueuePreviewVm, StartRemoteTaskVm,
} from '@/types';
import {
  byId, click, deferred, page, press, reads, renderPage, scope, select, typeInto,
} from './remote-task-board-fixture';

const preview = reads.previewRemoteQueuedTask;
const start = reads.startRemoteQueuedTask;
const projects = reads.getConversationWorkspaces;
const reviewEdit = reads.reviewLocalDeliveryEdit;
const saveEdit = reads.saveLocalDeliveryEdit;
const reviewDefects = reads.reviewLocalDeliveryDefects;

const locator = { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId: 'two' };
const project: ConversationWorkspaceVm = { projectId: 'local-project', name: 'Repo', workspacePath: '' };
const readyPreview: RemoteQueuePreviewVm = {
  ...locator, goal: 'Check refunds', materials: [], requirements: [], feedback: null,
  content: 'task prompt body', canExecute: true,
};
const draftDelivery: RemoteDeliveryOutcomeVm = {
  revision: 3, conclusion: 'fail', missingResult: false, manualOnly: false, editGeneration: 2, submission: null,
};

function started(delivery: RemoteDeliveryOutcomeVm | null = draftDelivery): StartRemoteTaskVm {
  return {
    remoteTaskId: 'two', runId: 'run-1', runStatus: 'completed', runOutcome: 'success', delivery,
  };
}

function editReviewVm(overrides: Partial<LocalDeliveryEditReviewVm> = {}): LocalDeliveryEditReviewVm {
  return {
    remoteTaskId: 'two', revision: 3, editGeneration: 2, conclusion: 'fail',
    fields: [], attachments: [], reason: 'Old reason', note: 'Old note',
    bugIds: [], lockedBugIds: [], remaining: [], ...overrides,
  };
}

function editResultVm(delivery: RemoteDeliveryOutcomeVm): LocalDeliveryEditResultVm {
  return { remoteTaskId: 'two', delivery };
}

const sheet = () => byId('delivery-edit-sheet');

async function startDraft(result: StartRemoteTaskVm = started()) {
  start.mockResolvedValue(result);
  await renderPage();
  await click(byId('remote-prepare-two'));
  await act(async () => {});
  await select('remote-queue-project', project.name);
  await select('remote-queue-agent', 'Agent A');
  await click(byId('remote-queue-start'));
  await act(async () => {});
}

async function openEdit() {
  await click(byId('remote-result-edit'));
  await act(async () => {});
}

describe('local delivery draft editing', () => {
  beforeEach(() => {
    projects.mockResolvedValue([project]);
    preview.mockResolvedValue(readyPreview);
  });

  it('shows the edit action beside review for draft results', async () => {
    await startDraft();
    expect(byId('remote-result-edit').textContent).toContain(i18n.t('remote.result.editAction'));
    expect(byId('remote-result-review-submit')).toBeTruthy();
    expect(document.querySelector('[data-testid="remote-result-supplement"]')).toBeNull();
  });

  it('hides the edit action when the result is missing a draft', async () => {
    await startDraft(started({
      revision: 4, conclusion: null, missingResult: true, manualOnly: false, editGeneration: 0, submission: null,
    }));
    expect(document.querySelector('[data-testid="remote-result-edit"]')).toBeNull();
    expect(byId('remote-result-supplement')).toBeTruthy();
  });

  it('hides the edit action when the result already has a submission', async () => {
    await startDraft(started({
      revision: 3, conclusion: 'fail', missingResult: false, manualOnly: false, editGeneration: 2,
      submission: { revision: 3, mode: 'explicit', state: 'accepted', step: 'conclusion' },
    }));
    expect(document.querySelector('[data-testid="remote-result-edit"]')).toBeNull();
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();
  });

  it('opens a prefilled edit sheet with current values, locked fields, attachments, locked defects, and remaining defects', async () => {
    reviewEdit.mockResolvedValue(editReviewVm({
      fields: [
        { key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old summary', locked: false },
        { key: 'score', name: 'Score', kind: 'number', required: true, options: [], current: 3.5, locked: false },
        { key: 'report', name: 'Report', kind: 'file', required: false, options: [], current: '11111111-1111-4111-8111-111111111111', locked: false },
        { key: 'material', name: 'Material', kind: 'file', required: false, options: [], current: 'local-material.bin', locked: true },
      ],
      reason: 'Retry path fails',
      note: 'Please check',
      attachments: [{ field: 'report', name: 'evidence.png', bytes: 2048 }],
      bugIds: ['11111111-1111-4111-8111-111111111111'],
      lockedBugIds: ['22222222-2222-4222-8222-222222222222'],
      remaining: [{ ordinal: 0, title: 'Retry bug', severity: 'critical', foundStage: 'test' }],
    }));
    await startDraft();
    await openEdit();

    expect(reviewEdit).toHaveBeenCalledTimes(1);
    expect(reviewEdit.mock.calls[0][0]).toEqual({ locator, revision: 3, editGeneration: 2 });

    const content = sheet().textContent ?? '';
    expect(content).toContain(i18n.t('remote.edit.reviewTitle'));
    expect(byId('delivery-edit-conclusion-fail').getAttribute('aria-pressed')).toBe('true');
    expect((byId('delivery-edit-field-summary') as HTMLInputElement).value).toBe('Old summary');
    expect((byId('delivery-edit-field-score') as HTMLInputElement).value).toBe('3.5');
    expect((byId('delivery-edit-field-report') as HTMLInputElement).value)
      .toBe('11111111-1111-4111-8111-111111111111');
    const locked = byId('delivery-edit-field-material');
    expect(locked.textContent).toContain('local-material.bin');
    expect(locked.textContent).toContain(i18n.t('remote.edit.lockedField'));
    expect(locked.querySelector('input, textarea')).toBeNull();
    expect((byId('delivery-edit-reason') as HTMLTextAreaElement).value).toBe('Retry path fails');
    expect((byId('delivery-edit-note') as HTMLTextAreaElement).value).toBe('Please check');
    expect((byId('delivery-edit-bug-ids') as HTMLTextAreaElement).value)
      .toBe('11111111-1111-4111-8111-111111111111');
    expect(content).toContain(i18n.t('remote.edit.lockedBugIdsLabel'));
    expect(content).toContain(i18n.t('remote.edit.lockedBugIdsHint'));
    expect(content).toContain('22222222-2222-4222-8222-222222222222');
    expect((byId('delivery-edit-remaining-title-0') as HTMLInputElement).value).toBe('Retry bug');
    expect(content).toContain(i18n.t('remote.pending.attachmentsLabel'));
    expect(content).toContain('report');
    expect(content).toContain('evidence.png');
    expect(content).toContain(formatSize(2048));
    expect(content).toContain(i18n.t('remote.edit.remainingDefectsLabel'));
  });

  it('hides fields and note for blocked drafts while showing locked entries', async () => {
    reviewEdit.mockResolvedValue(editReviewVm({
      conclusion: 'blocked',
      blockCategory: 'issue',
      blockIssueId: '44444444-4444-4444-8444-444444444444',
      reason: 'Blocked by issue',
      note: 'Hidden note',
      fields: [
        { key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old summary', locked: false },
      ],
      attachments: [{ field: 'report', name: 'evidence.png', bytes: 1024 }],
      lockedBugIds: ['22222222-2222-4222-8222-222222222222'],
    }));
    await startDraft();
    await openEdit();

    expect(document.querySelector('[data-testid="delivery-edit-field-summary"]')).toBeNull();
    expect(document.querySelector('[data-testid="delivery-edit-note"]')).toBeNull();
    expect(byId('delivery-edit-conclusion-blocked').getAttribute('aria-pressed')).toBe('true');
    expect((byId('delivery-edit-reason') as HTMLTextAreaElement).value).toBe('Blocked by issue');
    expect((byId('delivery-edit-block-issue') as HTMLInputElement).value)
      .toBe('44444444-4444-4444-8444-444444444444');
    expect(sheet().textContent).toContain('22222222-2222-4222-8222-222222222222');
    expect(sheet().textContent).toContain(i18n.t('remote.edit.lockedBugIdsLabel'));
    expect(sheet().textContent).toContain(i18n.t('remote.edit.lockedBlocked'));
  });

  it('saves only changed edit content, disables during save, updates the result, and lets review use the new revision', async () => {
    reviewEdit.mockResolvedValue(editReviewVm({
      reason: 'Old reason',
      note: 'Old note',
      fields: [
        { key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old summary', locked: false },
        { key: 'score', name: 'Score', kind: 'number', required: true, options: [], current: 3.5, locked: false },
        { key: 'status', name: 'Status', kind: 'enum', required: true, options: ['ok', 'risky'], current: 'ok', locked: false },
        { key: 'report', name: 'Report', kind: 'file', required: false, options: [], current: '11111111-1111-4111-8111-111111111111', locked: false },
        { key: 'material', name: 'Material', kind: 'file', required: false, options: [], current: 'local-material.bin', locked: true },
      ],
      bugIds: ['11111111-1111-4111-8111-111111111111'],
      remaining: [
        { ordinal: 0, title: 'Keep me', severity: 'major', foundStage: 'test' },
        { ordinal: 1, title: 'Remove me', severity: 'minor', foundStage: 'dev' },
      ],
    }));
    const pendingSave = deferred<LocalDeliveryEditResultVm>();
    saveEdit.mockReturnValueOnce(pendingSave.promise);
    reviewDefects.mockResolvedValue({
      handle: 'review-handle', remoteTaskId: 'two', revision: 4, editGeneration: 4, conclusion: 'fail',
      fields: [], attachments: [], defects: [], bugIds: [], bugIdCount: 0, confirmed: false,
    });

    await startDraft();
    await openEdit();

    await typeInto(byId('delivery-edit-field-summary'), 'New summary');
    await typeInto(byId('delivery-edit-field-score'), '4.5');
    await select('delivery-edit-field-status', 'risky');
    await typeInto(byId('delivery-edit-field-report'), 'https://example.com/report');
    await typeInto(byId('delivery-edit-note'), 'New note');
    await typeInto(byId('delivery-edit-reason'), 'New reason');
    await typeInto(byId('delivery-edit-remaining-title-0'), 'Edited keep me');
    await select('delivery-edit-remaining-severity-0', i18n.t('remote.pending.defectSeverity.critical'));
    await click(byId('delivery-edit-remaining-remove-1'));
    await click(byId('delivery-edit-add-defect'));
    await typeInto(byId('delivery-edit-appended-title-0'), 'New bug');
    await select('delivery-edit-appended-severity-0', i18n.t('remote.pending.defectSeverity.blocker'));
    await select('delivery-edit-appended-stage-0', i18n.t('remote.pending.foundStage.production'));
    await typeInto(
      byId('delivery-edit-bug-ids'),
      '11111111-1111-4111-8111-111111111111\n33333333-3333-4333-8333-333333333333',
    );
    expect(byId('delivery-edit-save').matches(':disabled')).toBe(false);

    await click(byId('delivery-edit-save'));
    expect(saveEdit).toHaveBeenCalledTimes(1);
    const request = saveEdit.mock.calls[0][0];
    expect(request).toEqual({
      locator,
      revision: 3,
      editGeneration: 2,
      changes: {
        conclusion: 'fail',
        fields: {
          summary: 'New summary', score: 4.5, status: 'risky', report: 'https://example.com/report',
        },
        reason: 'New reason',
        bugIds: ['11111111-1111-4111-8111-111111111111', '33333333-3333-4333-8333-333333333333'],
        proposals: [
          { ordinal: 0, defect: { title: 'Edited keep me', severity: 'critical', foundStage: 'test' } },
          { ordinal: 1, defect: null },
        ],
        appendProposals: [{ title: 'New bug', severity: 'blocker', foundStage: 'production' }],
        note: { action: 'set', value: 'New note' },
      },
    });
    expect(request.changes.fields).not.toHaveProperty('material');
    expect(request.changes).not.toHaveProperty('blockCategory');

    const savingButton = byId('delivery-edit-save');
    expect(savingButton.matches(':disabled')).toBe(true);
    expect(savingButton.textContent).toContain(i18n.t('remote.edit.saving'));
    expect(byId('delivery-edit-discard').matches(':disabled')).toBe(true);
    await click(savingButton);
    expect(saveEdit).toHaveBeenCalledTimes(1);

    await act(async () => {
      pendingSave.resolve(editResultVm({
        revision: 4, conclusion: 'fail', missingResult: false, manualOnly: true, editGeneration: 4, submission: null,
      }));
      await Promise.resolve();
    });
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-edit-sheet"]')).toBeNull();
    expect(byId('remote-queue-result')).toBeTruthy();
    expect(byId('remote-result-edit')).toBeTruthy();
    expect(byId('remote-result-review-submit')).toBeTruthy();

    await click(byId('remote-result-review-submit'));
    await act(async () => {});
    expect(reviewDefects).toHaveBeenCalledTimes(1);
    expect(reviewDefects.mock.calls[0][0]).toEqual({ locator, revision: 4 });
  });

  it('closes on discard without a backend write and keeps the result unchanged', async () => {
    reviewEdit.mockResolvedValue(editReviewVm({
      fields: [
        { key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old summary', locked: false },
      ],
    }));
    await startDraft();
    await openEdit();

    await click(byId('delivery-edit-discard'));
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-edit-sheet"]')).toBeNull();
    expect(byId('remote-queue-result')).toBeTruthy();
    expect(byId('remote-result-edit').matches(':disabled')).toBe(false);

    await click(byId('remote-result-edit'));
    await act(async () => {});
    expect(reviewEdit).toHaveBeenCalledTimes(2);
    expect(reviewEdit.mock.calls[1][0]).toEqual({ locator, revision: 3, editGeneration: 2 });
  });

  it('reloads on save conflict and marks the result stale when reload also conflicts', async () => {
    reviewEdit.mockResolvedValueOnce(editReviewVm({ reason: 'Old reason' }))
      .mockResolvedValueOnce(editReviewVm({ reason: 'Server reason' }));
    saveEdit.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await startDraft();
    await openEdit();

    await typeInto(byId('delivery-edit-reason'), 'Local change');
    await click(byId('delivery-edit-save'));
    await act(async () => {});
    expect(reviewEdit).toHaveBeenCalledTimes(2);
    expect(reviewEdit.mock.calls[1][0]).toEqual({ locator, revision: 3, editGeneration: 2 });
    expect(sheet()).toBeTruthy();
    expect(document.querySelector('[data-testid="delivery-edit-error"]')).toBeNull();
    expect((byId('delivery-edit-reason') as HTMLTextAreaElement).value).toBe('Server reason');

    await typeInto(byId('delivery-edit-reason'), 'Second change');
    saveEdit.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    reviewEdit.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await click(byId('delivery-edit-save'));
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-edit-sheet"]')).toBeNull();
    expect(byId('remote-result-stale').textContent).toContain(i18n.t('remote.delivery.staleResult'));
    expect(document.querySelector('[data-testid="remote-result-edit"]')).toBeNull();
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();
  });

  it('marks the result stale when the initial edit review conflicts', async () => {
    reviewEdit.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await startDraft();
    await openEdit();
    expect(document.querySelector('[data-testid="delivery-edit-sheet"]')).toBeNull();
    expect(byId('remote-result-stale')).toBeTruthy();
    expect(document.querySelector('[data-testid="remote-result-edit"]')).toBeNull();
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();
  });

  it('shows a localized review failure and retries into the edit form', async () => {
    reviewEdit.mockRejectedValueOnce({ code: 'delivery.unavailable', params: {} })
      .mockResolvedValueOnce(editReviewVm({ reason: 'Retry now works' }));
    await startDraft();

    await openEdit();
    expect(sheet().textContent).toContain(i18n.t('remote.edit.reviewFailed'));
    expect(sheet().textContent).toContain(i18n.t('errors.delivery.unavailable'));
    expect(byId('delivery-edit-retry')).toBeTruthy();
    expect(document.querySelector('[data-testid="delivery-edit-save"]')).toBeNull();
    expect(reviewEdit).toHaveBeenCalledTimes(1);

    await click(byId('delivery-edit-retry'));
    await act(async () => {});
    expect(reviewEdit).toHaveBeenCalledTimes(2);
    expect(document.querySelector('[data-testid="delivery-edit-retry"]')).toBeNull();
    expect(byId('delivery-edit-save')).toBeTruthy();
    expect((byId('delivery-edit-reason') as HTMLTextAreaElement).value).toBe('Retry now works');
  });

  it('disables unchanged or malformed edits and shows localized validation and revision_invalid errors', async () => {
    reviewEdit.mockResolvedValue(editReviewVm({
      reason: 'Same reason',
      fields: [{ key: 'due', name: 'Due', kind: 'date', required: false, options: [], locked: false }],
    }));
    await startDraft();
    await openEdit();

    expect(byId('delivery-edit-no-changes').textContent).toContain(i18n.t('remote.edit.noChanges'));
    expect(byId('delivery-edit-save').matches(':disabled')).toBe(true);
    expect(byId('delivery-edit-discard').matches(':disabled')).toBe(false);

    await typeInto(byId('delivery-edit-field-due'), '2026/12/23');
    expect(byId('delivery-edit-validation').textContent)
      .toContain(i18n.t('remote.edit.invalidFormat'));
    expect(byId('delivery-edit-save').matches(':disabled')).toBe(true);
    expect(document.querySelector('[data-testid="delivery-edit-no-changes"]')).toBeNull();

    await typeInto(byId('delivery-edit-field-due'), '2026-12-23');
    expect(document.querySelector('[data-testid="delivery-edit-validation"]')).toBeNull();
    expect(byId('delivery-edit-save').matches(':disabled')).toBe(false);

    saveEdit.mockRejectedValueOnce({ code: 'delivery.revision_invalid', params: {} });
    await click(byId('delivery-edit-save'));
    await act(async () => {});
    expect(saveEdit).toHaveBeenCalledTimes(1);
    expect(byId('delivery-edit-error').textContent)
      .toContain(i18n.t('errors.delivery.revision_invalid'));
    expect(byId('delivery-edit-sheet')).toBeTruthy();
  });

  it('closes the edit sheet without saving and preserves the preparation sheet context', async () => {
    reviewEdit.mockResolvedValue(editReviewVm());
    await startDraft();
    await openEdit();
    await press(byId('delivery-edit-sheet'), 'Escape');
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-edit-sheet"]')).toBeNull();
    expect(byId('remote-queue-result')).toBeTruthy();
    expect(byId('remote-queue-supplement')).toBeTruthy();
    expect(saveEdit).not.toHaveBeenCalled();
  });
});
