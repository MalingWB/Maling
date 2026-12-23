/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import type {
  LocalDeliveryReviewVm, LocalDeliveryRevisionVm, LocalPendingCategory, LocalPendingItemVm, LocalPendingPageVm,
  LocalPendingQuery, LocalRevisionSavedVm, RemoteDeliveryOutcomeVm,
} from '@/types';
import {
  byId, click, deferred, page, press, reads, renderPage, scope, select, space, typeInto,
} from './remote-task-board-fixture';

const reviewRevision = reads.reviewLocalDeliveryRevision;
const saveRevision = reads.saveLocalDeliveryRevision;
const reviewDefects = reads.reviewLocalDeliveryDefects;
const submitDelivery = reads.submitLocalDelivery;
const pendingReads = reads.listLocalPendingSubmissions;

const ROW_OPERATION_ID = '10000000-0000-4000-8000-000000000201';
const expectedLocator = {
  workspaceId: space.id,
  bindingGeneration: scope.bindingGeneration,
  runtimeId: page.runtimeId,
  registrationId: page.registrationId,
  remoteTaskId: 'revise-row',
};

type SubmissionItem = Extract<LocalPendingItemVm, { kind: 'submission' }>;

function submission(remoteTaskId: string, overrides: Partial<SubmissionItem> = {}): LocalPendingItemVm {
  return {
    kind: 'submission', remoteTaskId, operationId: ROW_OPERATION_ID, updatedAt: 1_757_379_600, revision: 2,
    mode: 'explicit', state: 'rejected', step: 'conclusion', ...overrides,
  };
}

function respond(query: LocalPendingQuery, items: LocalPendingItemVm[]): LocalPendingPageVm {
  return {
    workspaceId: query.workspaceId,
    bindingGeneration: query.bindingGeneration,
    runtimeId: page.runtimeId,
    registrationId: page.registrationId,
    category: query.category,
    items,
    nextCursor: null,
  };
}

function revisionVm(overrides: Partial<LocalDeliveryRevisionVm> = {}): LocalDeliveryRevisionVm {
  return {
    handle: 'revision-handle',
    remoteTaskId: 'revise-row',
    revision: 2,
    editGeneration: 1,
    conclusion: 'fail',
    fields: [],
    reason: 'Proof incomplete',
    note: 'Initial note',
    attachments: [],
    bugIds: [],
    lockedBugIds: [],
    remaining: [],
    ...overrides,
  };
}

function reviewVm(overrides: Partial<LocalDeliveryReviewVm> = {}): LocalDeliveryReviewVm {
  return {
    handle: 'review-handle',
    remoteTaskId: 'revise-row',
    revision: 3,
    editGeneration: 2,
    conclusion: 'fail',
    fields: [],
    attachments: [],
    defects: [],
    bugIds: [],
    bugIdCount: 0,
    confirmed: false,
    ...overrides,
  };
}

function savedVm(delivery: RemoteDeliveryOutcomeVm): LocalRevisionSavedVm {
  return { remoteTaskId: 'revise-row', delivery };
}

const revisionsByCategory = (items: Partial<Record<LocalPendingCategory, LocalPendingItemVm[]>>) => {
  pendingReads.mockImplementation(async query => respond(query, items[query.category] ?? []));
};

const sheet = () => byId('delivery-revision-sheet');

async function renderReviseTab() {
  await renderPage();
  await press(byId('local-pending-tab-revise'), 'Enter');
  await act(async () => {});
}

async function openRevision(item: LocalPendingItemVm = submission('revise-row'), value: LocalDeliveryRevisionVm) {
  revisionsByCategory({ revise: [item] });
  reviewRevision.mockResolvedValue(value);
  await renderReviseTab();
  await click(byId(`local-pending-revise-${item.remoteTaskId}`));
  await act(async () => {});
}

describe('local delivery revision', () => {
  it('shows the revise action only on revise rows and opens a prefilled revision sheet', async () => {
    revisionsByCategory({
      verify: [submission('verify-row')],
      revise: [submission('revise-row')],
      continue: [submission('continue-row')],
    });
    const richReview = revisionVm({
      fields: [
        { key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old summary', locked: false },
        { key: 'score', name: 'Score', kind: 'number', required: true, options: [], current: 3.5, locked: false },
        { key: 'status', name: 'Status', kind: 'enum', required: true, options: ['ok', 'risky'], current: 'ok', locked: false },
        { key: 'locked_field', name: 'Locked field', kind: 'text', required: false, options: [], current: 'fixed value', locked: true },
      ],
      reason: 'Retry path fails',
      note: 'Please check',
      attachments: [{ field: 'report', name: 'evidence.png', bytes: 2048 }],
      bugIds: ['11111111-1111-4111-8111-111111111111'],
      lockedBugIds: ['22222222-2222-4222-8222-222222222222'],
      remaining: [{ ordinal: 0, title: 'Retry bug', severity: 'critical', foundStage: 'test' }],
    });
    reviewRevision.mockResolvedValue(richReview);

    await renderPage();
    expect(document.querySelector('[data-testid="local-pending-revise-verify-row"]')).toBeNull();
    await press(byId('local-pending-tab-continue'), 'Enter');
    await act(async () => {});
    expect(document.querySelector('[data-testid="local-pending-revise-continue-row"]')).toBeNull();
    await press(byId('local-pending-tab-revise'), 'Enter');
    await act(async () => {});
    const reviseButton = byId('local-pending-revise-revise-row');
    expect(reviseButton.textContent).toContain(i18n.t('remote.pending.reviseAction'));

    await click(reviseButton);
    await act(async () => {});
    expect(reviewRevision).toHaveBeenCalledTimes(1);
    expect(reviewRevision.mock.calls[0][0]).toEqual({
      locator: expectedLocator,
      revision: 2,
      operationId: ROW_OPERATION_ID,
    });

    const content = sheet().textContent ?? '';
    expect(content).toContain(i18n.t('remote.revision.reviewTitle'));
    expect(content).toContain(i18n.t('remote.pending.conclusionLabel'));
    expect(byId('delivery-revision-conclusion-fail').getAttribute('aria-pressed')).toBe('true');
    expect((byId('delivery-revision-field-summary') as HTMLInputElement).value).toBe('Old summary');
    expect((byId('delivery-revision-field-score') as HTMLInputElement).value).toBe('3.5');
    expect(byId('delivery-revision-field-status').textContent).toContain('ok');
    const locked = byId('delivery-revision-field-locked_field');
    expect(locked.textContent).toContain('fixed value');
    expect(locked.textContent).toContain(i18n.t('remote.revision.lockedField'));
    expect(locked.querySelector('input, textarea')).toBeNull();
    expect((byId('delivery-revision-reason') as HTMLTextAreaElement).value).toBe('Retry path fails');
    expect((byId('delivery-revision-note') as HTMLTextAreaElement).value).toBe('Please check');
    expect((byId('delivery-revision-bug-ids') as HTMLTextAreaElement).value)
      .toBe('11111111-1111-4111-8111-111111111111');
    expect(content).toContain(i18n.t('remote.revision.lockedBugIdsLabel'));
    expect(content).toContain('22222222-2222-4222-8222-222222222222');
    expect((byId('delivery-revision-remaining-title-0') as HTMLInputElement).value).toBe('Retry bug');
    expect(content).toContain(i18n.t('remote.pending.attachmentsLabel'));
    expect(content).toContain('report');
    expect(content).toContain('evidence.png');
    expect(content).toContain(formatSize(2048));
  });

  it('sends only changed revision content, opens the review sheet, and supports reopening after close', async () => {
    const value = revisionVm({
      reason: 'Old reason',
      note: 'Old note',
      fields: [
        { key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old summary', locked: false },
        { key: 'score', name: 'Score', kind: 'number', required: true, options: [], current: 3.5, locked: false },
        { key: 'optional', name: 'Optional', kind: 'text', required: false, options: [], current: 'drop me', locked: false },
        { key: 'locked_field', name: 'Locked', kind: 'text', required: false, options: [], current: 'fixed', locked: true },
      ],
      bugIds: ['11111111-1111-4111-8111-111111111111'],
      remaining: [
        { ordinal: 0, title: 'Keep me', severity: 'major', foundStage: 'test' },
        { ordinal: 1, title: 'Remove me', severity: 'minor', foundStage: 'dev' },
      ],
    });
    const pendingSave = deferred<LocalRevisionSavedVm>();
    saveRevision.mockReturnValueOnce(pendingSave.promise);
    reviewDefects.mockResolvedValue(reviewVm({ revision: 3 }));

    await openRevision(submission('revise-row'), value);

    await typeInto(byId('delivery-revision-field-summary'), 'New summary');
    await typeInto(byId('delivery-revision-field-score'), '4.5');
    await typeInto(byId('delivery-revision-field-optional'), '');
    await typeInto(byId('delivery-revision-note'), 'New note');
    await typeInto(byId('delivery-revision-reason'), 'New reason');
    await typeInto(byId('delivery-revision-remaining-title-0'), 'Edited keep me');
    await select('delivery-revision-remaining-severity-0', i18n.t('remote.pending.defectSeverity.critical'));
    await click(byId('delivery-revision-remaining-remove-1'));
    await click(byId('delivery-revision-add-defect'));
    await typeInto(byId('delivery-revision-appended-title-0'), 'New bug');
    await select('delivery-revision-appended-severity-0', i18n.t('remote.pending.defectSeverity.blocker'));
    await select('delivery-revision-appended-stage-0', i18n.t('remote.pending.foundStage.production'));
    await typeInto(
      byId('delivery-revision-bug-ids'),
      '11111111-1111-4111-8111-111111111111\n33333333-3333-4333-8333-333333333333',
    );
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(false);

    await click(byId('delivery-revision-save'));
    expect(saveRevision).toHaveBeenCalledTimes(1);
    const request = saveRevision.mock.calls[0][0];
    expect(request).toEqual({
      locator: expectedLocator,
      handle: 'revision-handle',
      changes: {
        conclusion: 'fail',
        fields: { summary: 'New summary', score: 4.5, optional: null },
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
    expect(request.changes).not.toHaveProperty('blockCategory');
    expect(request.changes).not.toHaveProperty('blockIssueId');

    const savingButton = byId('delivery-revision-save');
    expect(savingButton.matches(':disabled')).toBe(true);
    expect(savingButton.textContent).toContain(i18n.t('remote.revision.saving'));
    await click(savingButton);
    expect(saveRevision).toHaveBeenCalledTimes(1);

    const pendingReadsBeforeSave = pendingReads.mock.calls.length;
    await act(async () => {
      pendingSave.resolve(savedVm({
        revision: 3, conclusion: 'fail', missingResult: false, manualOnly: true, editGeneration: 2, submission: null,
      }));
      await Promise.resolve();
    });
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-revision-sheet"]')).toBeNull();
    expect(byId('delivery-review-sheet')).toBeTruthy();
    expect(reviewDefects).toHaveBeenCalledWith({ locator: expectedLocator, revision: 3 });
    expect(pendingReads.mock.calls.length).toBeGreaterThanOrEqual(pendingReadsBeforeSave);

    const pendingBeforeClose = pendingReads.mock.calls.length;
    await press(byId('delivery-review-sheet'), 'Escape');
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-review-sheet"]')).toBeNull();
    expect(pendingReads.mock.calls.length).toBeGreaterThan(pendingBeforeClose);
    const reopen = byId('local-pending-revision-review');
    expect(reopen.textContent).toContain(i18n.t('remote.revision.pendingReviewAction'));

    await click(reopen);
    await act(async () => {});
    expect(byId('delivery-review-sheet')).toBeTruthy();
    expect(reviewDefects.mock.calls.length).toBeGreaterThan(1);

    submitDelivery.mockResolvedValue(savedVm({
      revision: 3, conclusion: 'fail', missingResult: false, manualOnly: false, editGeneration: 2,
      submission: { revision: 3, mode: 'explicit', state: 'accepted', step: 'conclusion' },
    }));
    const pendingBeforeSubmit = pendingReads.mock.calls.length;
    await click(byId('delivery-review-submit'));
    await act(async () => {});
    expect(submitDelivery).toHaveBeenCalledTimes(1);
    expect(submitDelivery.mock.calls[0][0]).toEqual({
      locator: expectedLocator, revision: 3, editGeneration: 2,
    });
    expect(document.querySelector('[data-testid="delivery-review-sheet"]')).toBeNull();
    expect(document.querySelector('[data-testid="local-pending-revision-review"]')).toBeNull();
    expect(pendingReads.mock.calls.length).toBeGreaterThan(pendingBeforeSubmit);
  });

  it('keeps pass revisions free of fail-only changes and clears notes explicitly', async () => {
    const value = revisionVm({
      conclusion: 'pass',
      reason: 'Legacy reason',
      note: 'Old note',
      fields: [{ key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old', locked: false }],
      remaining: [{ ordinal: 0, title: 'Legacy defect', severity: 'major', foundStage: 'test' }],
    });
    saveRevision.mockResolvedValue(savedVm({
      revision: 3, conclusion: 'pass', missingResult: false, manualOnly: true, editGeneration: 2, submission: null,
    }));
    reviewDefects.mockResolvedValue(reviewVm({ conclusion: 'pass', revision: 3 }));

    await openRevision(submission('revise-row'), value);
    expect(byId('delivery-revision-conclusion-pass').getAttribute('aria-pressed')).toBe('true');
    expect(document.querySelector('[data-testid="delivery-revision-reason"]')).toBeNull();
    expect(document.querySelector('[data-testid="delivery-revision-bug-ids"]')).toBeNull();
    expect(document.querySelector('[data-testid="delivery-revision-add-defect"]')).toBeNull();

    await typeInto(byId('delivery-revision-field-summary'), 'New');
    await typeInto(byId('delivery-revision-note'), '');
    await click(byId('delivery-revision-save'));
    await act(async () => {});
    expect(saveRevision).toHaveBeenCalledTimes(1);
    const changes = saveRevision.mock.calls[0][0].changes;
    expect(changes).toEqual({ conclusion: 'pass', fields: { summary: 'New' }, note: { action: 'clear' } });
    expect(changes).not.toHaveProperty('reason');
    expect(changes).not.toHaveProperty('bugIds');
    expect(changes).not.toHaveProperty('proposals');
    expect(changes).not.toHaveProperty('appendProposals');
    expect(changes).not.toHaveProperty('blockCategory');
    expect(changes).not.toHaveProperty('blockIssueId');
  });

  it('disables pass and blocked when locked bugs exist and disables blocked with local attachments', async () => {
    const value = revisionVm({
      lockedBugIds: ['22222222-2222-4222-8222-222222222222'],
      attachments: [{ field: 'report', name: 'evidence.png', bytes: 1024 }],
    });
    await openRevision(submission('revise-row'), value);
    expect(byId('delivery-revision-conclusion-pass').matches(':disabled')).toBe(true);
    expect(byId('delivery-revision-conclusion-blocked').matches(':disabled')).toBe(true);
    expect(byId('delivery-revision-conclusion-fail').matches(':disabled')).toBe(false);
    expect(byId('delivery-revision-locked-conclusion').textContent)
      .toContain(i18n.t('remote.revision.lockedConclusion'));
    expect(byId('delivery-revision-locked-blocked').textContent)
      .toContain(i18n.t('remote.revision.lockedBlocked'));
    expect(sheet().textContent).toContain('22222222-2222-4222-8222-222222222222');
    expect(sheet().textContent).toContain(i18n.t('remote.revision.lockedBugIdsLabel'));
  });

  it('switches to blocked with category/issue validation and omits fail-only fields', async () => {
    const value = revisionVm({
      reason: 'Old reason',
      note: undefined,
      bugIds: ['11111111-1111-4111-8111-111111111111'],
      remaining: [{ ordinal: 0, title: 'Retry bug', severity: 'major', foundStage: 'test' }],
    });
    saveRevision.mockResolvedValue(savedVm({
      revision: 3, conclusion: 'blocked', missingResult: false, manualOnly: true, editGeneration: 2, submission: null,
    }));
    reviewDefects.mockResolvedValue(reviewVm({ conclusion: 'blocked', revision: 3 }));

    await openRevision(submission('revise-row'), value);
    await click(byId('delivery-revision-conclusion-blocked'));
    expect(document.querySelector('[data-testid="delivery-revision-reason"]')).toBeTruthy();
    expect(document.querySelector('[data-testid="delivery-revision-bug-ids"]')).toBeNull();
    expect(document.querySelector('[data-testid="delivery-revision-add-defect"]')).toBeNull();
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(true);
    await select('delivery-revision-category', i18n.t('remote.pending.blockCategory.issue'));
    expect(byId('delivery-revision-block-issue')).toBeTruthy();
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-revision-block-issue'), 'not-an-issue');
    expect(byId('delivery-revision-validation').textContent)
      .toContain(i18n.t('remote.revision.invalidFormat'));
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-revision-block-issue'), '44444444-4444-4444-8444-444444444444');
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(false);

    await click(byId('delivery-revision-save'));
    await act(async () => {});
    expect(saveRevision).toHaveBeenCalledTimes(1);
    expect(saveRevision.mock.calls[0][0]).toEqual({
      locator: expectedLocator,
      handle: 'revision-handle',
      changes: {
        conclusion: 'blocked',
        blockCategory: 'issue',
        blockIssueId: '44444444-4444-4444-8444-444444444444',
        reason: 'Old reason',
      },
    });
  });

  it('disables unchanged or malformed revisions and shows format validation', async () => {
    const value = revisionVm({
      reason: 'Same reason',
      fields: [{ key: 'due', name: 'Due', kind: 'date', required: false, options: [], locked: false }],
    });
    await openRevision(submission('revise-row'), value);
    expect(byId('delivery-revision-no-changes').textContent).toContain(i18n.t('remote.revision.noChanges'));
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(true);

    await typeInto(byId('delivery-revision-field-due'), '2026/12/23');
    expect(byId('delivery-revision-validation').textContent)
      .toContain(i18n.t('remote.revision.invalidFormat'));
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(true);
    expect(document.querySelector('[data-testid="delivery-revision-no-changes"]')).toBeNull();

    await typeInto(byId('delivery-revision-field-due'), '2026-12-23');
    expect(document.querySelector('[data-testid="delivery-revision-validation"]')).toBeNull();
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(false);
  });

  it('shows localized revision_invalid save failures without closing the sheet', async () => {
    const value = revisionVm({
      fields: [{ key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], current: 'Old', locked: false }],
    });
    saveRevision.mockRejectedValueOnce({ code: 'delivery.revision_invalid', params: {} });
    await openRevision(submission('revise-row'), value);
    await typeInto(byId('delivery-revision-field-summary'), 'New');
    await click(byId('delivery-revision-save'));
    await act(async () => {});
    expect(saveRevision).toHaveBeenCalledTimes(1);
    expect(byId('delivery-revision-error').textContent)
      .toContain(i18n.t('errors.delivery.revision_invalid'));
    expect(byId('delivery-revision-sheet')).toBeTruthy();
  });

  it('shows a localized review failure and retries into the form', async () => {
    revisionsByCategory({ revise: [submission('revise-row')] });
    reviewRevision.mockRejectedValueOnce({ code: 'delivery.unavailable', params: {} })
      .mockResolvedValueOnce(revisionVm());
    await renderReviseTab();
    await click(byId('local-pending-revise-revise-row'));
    await act(async () => {});
    expect(sheet().textContent).toContain(i18n.t('remote.revision.reviewFailed'));
    expect(sheet().textContent).toContain(i18n.t('errors.delivery.unavailable'));
    expect(byId('delivery-revision-retry')).toBeTruthy();
    expect(document.querySelector('[data-testid="delivery-revision-save"]')).toBeNull();
    expect(reviewRevision).toHaveBeenCalledTimes(1);

    await click(byId('delivery-revision-retry'));
    await act(async () => {});
    expect(reviewRevision).toHaveBeenCalledTimes(2);
    expect(document.querySelector('[data-testid="delivery-revision-retry"]')).toBeNull();
    expect(byId('delivery-revision-save')).toBeTruthy();
  });

  it('closes the revision sheet and refreshes pending when the review conflicts', async () => {
    revisionsByCategory({ revise: [submission('revise-row')] });
    reviewRevision.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await renderReviseTab();
    const pendingBefore = pendingReads.mock.calls.length;
    await click(byId('local-pending-revise-revise-row'));
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-revision-sheet"]')).toBeNull();
    expect(pendingReads.mock.calls.length).toBeGreaterThan(pendingBefore);
    expect(document.querySelector('[data-testid="local-pending-revision-review"]')).toBeNull();
  });
});

describe('local delivery revision edge cases', () => {
  it('hides the revise action for upload-step rows', async () => {
    revisionsByCategory({
      revise: [submission('upload-row', { step: 'upload', field: 'report', state: 'not_sent' })],
    });
    await renderReviseTab();
    expect(document.querySelector('[data-testid="local-pending-revise-upload-row"]')).toBeNull();
    expect(byId('local-pending-view-upload-row')).toBeTruthy();
  });

  it('keeps blocked revisions valid without sending schema fields or notes', async () => {
    const value = revisionVm({
      conclusion: 'blocked',
      blockCategory: 'upstream',
      reason: 'Blocked before',
      note: 'Old note',
      fields: [{ key: 'summary', name: 'Summary', kind: 'text', required: true, options: [], locked: false }],
    });
    saveRevision.mockResolvedValue(savedVm({
      revision: 3, conclusion: 'blocked', missingResult: false, manualOnly: true, editGeneration: 2, submission: null,
    }));
    reviewDefects.mockResolvedValue(reviewVm({ conclusion: 'blocked', revision: 3 }));
    await openRevision(submission('revise-row'), value);

    expect(document.querySelector('[data-testid="delivery-revision-field-summary"]')).toBeNull();
    expect(document.querySelector('[data-testid="delivery-revision-note"]')).toBeNull();
    await typeInto(byId('delivery-revision-reason'), 'Blocked now');
    expect(byId('delivery-revision-save').matches(':disabled')).toBe(false);
    await click(byId('delivery-revision-save'));
    await act(async () => {});
    expect(saveRevision.mock.calls[0][0].changes).toEqual({
      conclusion: 'blocked', blockCategory: 'upstream', reason: 'Blocked now',
    });
    expect(saveRevision.mock.calls[0][0].changes).not.toHaveProperty('fields');
    expect(saveRevision.mock.calls[0][0].changes).not.toHaveProperty('note');
  });

  it('reloads the revision on save conflict and marks stale if the reload also conflicts', async () => {
    const value = revisionVm({ reason: 'Original reason' });
    revisionsByCategory({ revise: [submission('revise-row')] });
    reviewRevision.mockResolvedValueOnce(value).mockResolvedValueOnce(revisionVm({ reason: 'Server reason' }));
    saveRevision.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await renderReviseTab();
    await click(byId('local-pending-revise-revise-row'));
    await act(async () => {});

    await typeInto(byId('delivery-revision-reason'), 'Local change');
    await click(byId('delivery-revision-save'));
    await act(async () => {});
    expect(reviewRevision).toHaveBeenCalledTimes(2);
    expect(sheet()).toBeTruthy();
    expect(document.querySelector('[data-testid="delivery-revision-error"]')).toBeNull();

    await typeInto(byId('delivery-revision-reason'), 'Second change');
    saveRevision.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    reviewRevision.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await click(byId('delivery-revision-save'));
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-revision-sheet"]')).toBeNull();
  });
});
