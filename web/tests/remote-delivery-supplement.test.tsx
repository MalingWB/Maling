/** @vitest-environment jsdom */
import { act } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type {
  ConversationWorkspaceVm, LocalDeliverySupplementReviewVm, LocalSupplementFieldSpecVm,
  LocalSupplementSavedVm, RemoteDeliveryOutcomeVm, RemoteQueuePreviewVm, StartRemoteTaskVm,
} from '@/types';
import {
  byId, click, deferred, page, reads, renderPage, scope, select, typeInto,
} from './remote-task-board-fixture';

const preview = reads.previewRemoteQueuedTask;
const start = reads.startRemoteQueuedTask;
const projects = reads.getConversationWorkspaces;
const review = reads.reviewLocalDeliverySupplement;
const save = reads.saveLocalDeliverySupplement;

const locator = { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId: 'two' };
const project: ConversationWorkspaceVm = { projectId: 'local-project', name: 'Repo', workspacePath: '' };
const readyPreview: RemoteQueuePreviewVm = {
  ...locator, goal: 'Check refunds', materials: [], requirements: [], feedback: null,
  content: 'task prompt body', canExecute: true,
};

const missingDelivery: RemoteDeliveryOutcomeVm = {
  revision: 4, conclusion: null, missingResult: true, manualOnly: false, editGeneration: 0, submission: null,
};

function started(delivery: RemoteDeliveryOutcomeVm | null): StartRemoteTaskVm {
  return {
    remoteTaskId: 'two', runId: 'run-1', runStatus: 'completed', runOutcome: 'success', delivery,
  };
}

const missingResult = started(missingDelivery);

function reviewVm(overrides: Partial<LocalDeliverySupplementReviewVm> = {}): LocalDeliverySupplementReviewVm {
  return {
    handle: 'supplement-handle', remoteTaskId: 'two', revision: 4, editGeneration: 0,
    fields: [], ...overrides,
  };
}

const richFields: LocalSupplementFieldSpecVm[] = [
  { key: 'summary', name: 'Summary', kind: 'text', required: true, options: [] },
  { key: 'score', name: 'Score', kind: 'number', required: true, options: [] },
  { key: 'status', kind: 'enum', required: true, options: ['ok', 'risky'] },
  { key: 'detail', kind: 'long', required: false, options: [] },
  { key: 'due', kind: 'date', required: false, options: [] },
  { key: 'link', kind: 'link', required: false, options: [] },
  { key: 'evidence', kind: 'file', required: false, options: [] },
];

const optionalField: LocalSupplementFieldSpecVm = {
  key: 'optional_summary', name: 'Optional summary', kind: 'text', required: false, options: [],
};

const sheet = () => byId('delivery-supplement-sheet');

async function startDraft(result: StartRemoteTaskVm = missingResult) {
  start.mockResolvedValue(result);
  await renderPage();
  await click(byId('remote-prepare-two'));
  await act(async () => {});
  await select('remote-queue-project', project.name);
  await select('remote-queue-agent', 'Agent A');
  await click(byId('remote-queue-start'));
  await act(async () => {});
}

async function openSupplement() {
  await click(byId('remote-result-supplement'));
  await act(async () => {});
}

describe('local delivery supplement submission', () => {
  beforeEach(() => {
    projects.mockResolvedValue([project]);
    preview.mockResolvedValue(readyPreview);
  });

  it('opens the supplement sheet from a missing-result row and renders field specs without a preselected conclusion', async () => {
    review.mockResolvedValue(reviewVm({ fields: richFields }));
    await startDraft();
    expect(byId('remote-result-supplement').textContent).toContain(i18n.t('remote.result.supplementAction'));
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();

    await openSupplement();
    expect(review).toHaveBeenCalledTimes(1);
    expect(review.mock.calls[0][0]).toEqual({ locator, revision: 4 });

    const content = sheet().textContent ?? '';
    expect(content).toContain(i18n.t('remote.supplement.reviewTitle'));
    expect(content).toContain(i18n.t('remote.pending.conclusionLabel'));
    expect(byId('delivery-supplement-conclusion-pass').getAttribute('aria-pressed')).toBe('false');
    expect(byId('delivery-supplement-conclusion-fail').getAttribute('aria-pressed')).toBe('false');
    expect(byId('delivery-supplement-conclusion-blocked').getAttribute('aria-pressed')).toBe('false');
    expect(content).toContain(i18n.t('remote.supplement.conclusionRequired'));
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);

    await click(byId('delivery-supplement-conclusion-pass'));
    const fieldContent = sheet().textContent ?? '';
    expect(fieldContent).toContain('Summary');
    expect(fieldContent).toContain('Score');
    expect(fieldContent).toContain('status');
    expect(fieldContent).toContain(i18n.t('remote.supplement.fieldKind.text'));
    expect(fieldContent).toContain(i18n.t('remote.supplement.fieldKind.number'));
    expect(fieldContent).toContain(i18n.t('remote.supplement.fieldKind.enum'));
    expect(fieldContent).toContain(i18n.t('remote.supplement.fieldKind.long'));
    expect(fieldContent).toContain(i18n.t('remote.supplement.fieldKind.date'));
    expect(fieldContent).toContain(i18n.t('remote.supplement.fieldKind.link'));
    expect(fieldContent).toContain(i18n.t('remote.supplement.fieldKind.file'));
    expect(byId('delivery-supplement-field-summary')).toBeTruthy();
    expect(byId('delivery-supplement-field-score')).toBeTruthy();
    expect(byId('delivery-supplement-field-status').textContent).toContain(i18n.t('remote.supplement.chooseOption'));
    expect(byId('delivery-supplement-field-status')).toBeTruthy();
    expect(byId('delivery-supplement-field-detail')).toBeTruthy();
    expect(byId('delivery-supplement-field-due').getAttribute('placeholder')).toBe(i18n.t('remote.supplement.fieldDatePlaceholder'));
    expect(byId('delivery-supplement-field-link').getAttribute('placeholder')).toBe(i18n.t('remote.supplement.fieldLinkPlaceholder'));
    expect(byId('delivery-supplement-field-evidence').getAttribute('placeholder')).toBe(i18n.t('remote.supplement.fieldFilePlaceholder'));
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
  });

  it('saves a pass supplement with only filled fields, closes the sheet and updates the result', async () => {
    review.mockResolvedValue(reviewVm({ fields: richFields }));
    const pending = deferred<LocalSupplementSavedVm>();
    save.mockReturnValueOnce(pending.promise);
    await startDraft();
    await openSupplement();

    await click(byId('delivery-supplement-conclusion-pass'));
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-supplement-field-summary'), 'Refund retry verified');
    await typeInto(byId('delivery-supplement-field-score'), '3.5');
    await select('delivery-supplement-field-status', 'ok');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);

    const pendingReadsBefore = reads.listLocalPendingSubmissions.mock.calls.length;
    await click(byId('delivery-supplement-save'));
    expect(save).toHaveBeenCalledTimes(1);
    expect(save.mock.calls[0][0]).toEqual({
      locator,
      handle: 'supplement-handle',
      delivery: {
        conclusion: 'pass',
        fields: { summary: 'Refund retry verified', score: 3.5, status: 'ok' },
      },
    });
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('reason');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('note');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('defects');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('bugIds');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('category');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('blockIssueId');

    const saveButton = byId('delivery-supplement-save');
    expect(saveButton.matches(':disabled')).toBe(true);
    expect(saveButton.textContent).toContain(i18n.t('remote.supplement.saving'));
    await click(saveButton);
    expect(save).toHaveBeenCalledTimes(1);

    await act(async () => {
      pending.resolve({
        remoteTaskId: 'two',
        delivery: { revision: 5, conclusion: 'pass', missingResult: false, manualOnly: true, editGeneration: 2, submission: null },
      });
      await Promise.resolve();
    });
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-supplement-sheet"]')).toBeNull();
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultDraft'));
    expect(byId('remote-result-review-submit')).toBeTruthy();
    expect(document.querySelector('[data-testid="remote-result-supplement"]')).toBeNull();
    expect(reads.listLocalPendingSubmissions.mock.calls.length).toBeGreaterThan(pendingReadsBefore);
  });

  it('builds a fail supplement with reason, defects and parsed bug IDs, and removes defects', async () => {
    review.mockResolvedValue(reviewVm({ fields: [optionalField] }));
    save.mockResolvedValue({
      remoteTaskId: 'two',
      delivery: { revision: 5, conclusion: 'fail', missingResult: false, manualOnly: true, editGeneration: 2, submission: null },
    });
    await startDraft();
    await openSupplement();

    await click(byId('delivery-supplement-conclusion-fail'));
    await click(byId('delivery-supplement-add-defect'));
    await typeInto(byId('delivery-supplement-defect-title-0'), 'Temporary defect');
    await click(byId('delivery-supplement-defect-remove-0'));
    expect(document.querySelector('[data-testid="delivery-supplement-defect-title-0"]')).toBeNull();

    await click(byId('delivery-supplement-add-defect'));
    await typeInto(byId('delivery-supplement-defect-title-0'), 'Retry bug');
    await select('delivery-supplement-defect-severity-0', i18n.t('remote.pending.defectSeverity.critical'));
    await select('delivery-supplement-defect-found-stage-0', i18n.t('remote.pending.foundStage.dev'));
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);

    await typeInto(byId('delivery-supplement-reason'), 'Retry path still fails');
    await typeInto(
      byId('delivery-supplement-bug-ids'),
      '11111111-1111-4111-8111-111111111111\n22222222-2222-4222-8222-222222222222, 33333333-3333-4333-8333-333333333333',
    );
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);

    await click(byId('delivery-supplement-save'));
    expect(save).toHaveBeenCalledTimes(1);
    expect(save.mock.calls[0][0]).toEqual({
      locator,
      handle: 'supplement-handle',
      delivery: {
        conclusion: 'fail',
        reason: 'Retry path still fails',
        defects: [{ title: 'Retry bug', severity: 'critical', foundStage: 'dev' }],
        bugIds: [
          '11111111-1111-4111-8111-111111111111',
          '22222222-2222-4222-8222-222222222222',
          '33333333-3333-4333-8333-333333333333',
        ],
      },
    });
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('fields');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('note');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('category');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('blockIssueId');
  });

  it('builds a blocked supplement with category, linked issue and no pass/fail fields', async () => {
    review.mockResolvedValue(reviewVm({ fields: richFields }));
    save.mockResolvedValue({
      remoteTaskId: 'two',
      delivery: { revision: 5, conclusion: 'blocked', missingResult: false, manualOnly: true, editGeneration: 2, submission: null },
    });
    await startDraft();
    await openSupplement();

    await click(byId('delivery-supplement-conclusion-blocked'));
    expect(document.querySelector('[data-testid="delivery-supplement-field-summary"]')).toBeNull();
    expect(document.querySelector('[data-testid="delivery-supplement-note"]')).toBeNull();
    expect(document.querySelector('[data-testid="delivery-supplement-add-defect"]')).toBeNull();
    expect(byId('delivery-supplement-reason')).toBeTruthy();
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);

    await typeInto(byId('delivery-supplement-reason'), 'Waiting on upstream schema');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    await select('delivery-supplement-category', i18n.t('remote.pending.blockCategory.issue'));
    expect(byId('delivery-supplement-block-issue')).toBeTruthy();
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-supplement-block-issue'), '44444444-4444-4444-8444-444444444444');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);

    await click(byId('delivery-supplement-save'));
    expect(save).toHaveBeenCalledTimes(1);
    expect(save.mock.calls[0][0]).toEqual({
      locator,
      handle: 'supplement-handle',
      delivery: {
        conclusion: 'blocked',
        reason: 'Waiting on upstream schema',
        category: 'issue',
        blockIssueId: '44444444-4444-4444-8444-444444444444',
      },
    });
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('fields');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('note');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('defects');
    expect(save.mock.calls[0][0].delivery).not.toHaveProperty('bugIds');
  });

  it('shows a localized review failure and retries into the form', async () => {
    review.mockRejectedValueOnce({ code: 'delivery.unavailable', params: {} })
      .mockResolvedValueOnce(reviewVm());
    await startDraft();
    await openSupplement();

    expect(sheet().textContent).toContain(i18n.t('remote.supplement.reviewFailed'));
    expect(sheet().textContent).toContain(i18n.t('errors.delivery.unavailable'));
    expect(byId('delivery-supplement-retry')).toBeTruthy();
    expect(document.querySelector('[data-testid="delivery-supplement-save"]')).toBeNull();
    expect(review).toHaveBeenCalledTimes(1);

    await click(byId('delivery-supplement-retry'));
    await act(async () => {});
    expect(review).toHaveBeenCalledTimes(2);
    expect(review.mock.calls[1][0]).toEqual(review.mock.calls[0][0]);
    expect(document.querySelector('[data-testid="delivery-supplement-retry"]')).toBeNull();
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
  });

  it('shows a localized save failure without leaving the sheet', async () => {
    review.mockResolvedValue(reviewVm());
    save.mockRejectedValueOnce({ code: 'delivery.authority_unavailable', params: {} });
    await startDraft();
    await openSupplement();

    await click(byId('delivery-supplement-conclusion-pass'));
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);
    await click(byId('delivery-supplement-save'));
    await act(async () => {});
    expect(save).toHaveBeenCalledTimes(1);
    expect(byId('delivery-supplement-error').textContent).toContain(i18n.t('errors.delivery.authority_unavailable'));
    expect(byId('delivery-supplement-sheet')).toBeTruthy();
  });

  it('reloads the supplement review when saving conflicts', async () => {
    review.mockResolvedValueOnce(reviewVm({ handle: 'supplement-handle-1' }))
      .mockResolvedValueOnce(reviewVm({ handle: 'supplement-handle-2', revision: 4, editGeneration: 0 }));
    save.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} })
      .mockResolvedValueOnce({
        remoteTaskId: 'two',
        delivery: { revision: 5, conclusion: 'pass', missingResult: false, manualOnly: true, editGeneration: 2, submission: null },
      });
    await startDraft();
    await openSupplement();

    await click(byId('delivery-supplement-conclusion-pass'));
    await click(byId('delivery-supplement-save'));
    await act(async () => {});
    expect(review).toHaveBeenCalledTimes(2);
    expect(document.querySelector('[data-testid="delivery-supplement-error"]')).toBeNull();
    expect(byId('delivery-supplement-sheet')).toBeTruthy();
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);

    await click(byId('delivery-supplement-save'));
    await act(async () => {});
    expect(save).toHaveBeenCalledTimes(2);
    expect(save.mock.calls[1][0]).toMatchObject({ handle: 'supplement-handle-2' });
    expect(document.querySelector('[data-testid="delivery-supplement-sheet"]')).toBeNull();
  });

  it('marks the result stale and closes the supplement sheet when the review conflicts', async () => {
    review.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await startDraft();
    await openSupplement();

    expect(document.querySelector('[data-testid="delivery-supplement-sheet"]')).toBeNull();
    expect(byId('remote-result-stale').textContent).toContain(i18n.t('remote.delivery.staleResult'));
    expect(document.querySelector('[data-testid="remote-result-supplement"]')).toBeNull();
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();
  });
});

describe('local delivery supplement validation', () => {
  beforeEach(() => {
    projects.mockResolvedValue([project]);
    preview.mockResolvedValue(readyPreview);
  });

  it('validates field formats and preserves exact enum option values', async () => {
    review.mockResolvedValue(reviewVm({
      fields: [
        { key: 'due', kind: 'date', required: false, options: [] },
        { key: 'link', kind: 'link', required: false, options: [] },
        { key: 'evidence', kind: 'file', required: false, options: [] },
        { key: 'space', name: 'Spaced option', kind: 'enum', required: false, options: [' ok '] },
      ],
    }));
    save.mockResolvedValue({
      remoteTaskId: 'two',
      delivery: { revision: 5, conclusion: 'pass', missingResult: false, manualOnly: true, editGeneration: 2, submission: null },
    });
    await startDraft();
    await openSupplement();
    await click(byId('delivery-supplement-conclusion-pass'));

    await typeInto(byId('delivery-supplement-field-due'), '2026/12/23');
    expect(byId('delivery-supplement-validation').textContent).toContain(i18n.t('remote.supplement.invalidFormat'));
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);

    await typeInto(byId('delivery-supplement-field-due'), '2026-12-23');
    await typeInto(byId('delivery-supplement-field-link'), 'example.com');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-supplement-field-link'), 'https://example.com/report');
    await typeInto(byId('delivery-supplement-field-evidence'), 'report.pdf');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-supplement-field-evidence'), '11111111-1111-4111-8111-111111111111');
    expect(document.querySelector('[data-testid="delivery-supplement-validation"]')).toBeNull();
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);

    await select('delivery-supplement-field-space', ' ok ');
    await click(byId('delivery-supplement-save'));
    await act(async () => {});
    expect(save).toHaveBeenCalledTimes(1);
    expect(save.mock.calls[0][0].delivery.fields).toEqual({
      due: '2026-12-23',
      link: 'https://example.com/report',
      evidence: '11111111-1111-4111-8111-111111111111',
      space: ' ok ',
    });
  });

  it('supports prototype-named keys and refuses empty defects or invalid duplicate bug IDs', async () => {
    review.mockResolvedValueOnce(reviewVm({
      fields: [{ key: '__proto__', name: 'Proto field', kind: 'text', required: true, options: [] }],
    }));
    save.mockResolvedValue({
      remoteTaskId: 'two',
      delivery: { revision: 5, conclusion: 'pass', missingResult: false, manualOnly: true, editGeneration: 2, submission: null },
    });
    await startDraft();
    await openSupplement();
    await click(byId('delivery-supplement-conclusion-pass'));
    await typeInto(byId('delivery-supplement-field-__proto__'), 'safe');
    await click(byId('delivery-supplement-save'));
    await act(async () => {});
    expect(save).toHaveBeenCalledTimes(1);
    const fields = save.mock.calls[0][0].delivery.fields;
    expect(Object.prototype.hasOwnProperty.call(fields, '__proto__')).toBe(true);
    expect(fields['__proto__']).toBe('safe');
  });

  it('keeps fail/blocked inputs valid only with complete defects and valid UUID references', async () => {
    review.mockResolvedValue(reviewVm());
    save.mockResolvedValue({
      remoteTaskId: 'two',
      delivery: { revision: 5, conclusion: 'fail', missingResult: false, manualOnly: true, editGeneration: 2, submission: null },
    });
    await startDraft();
    await openSupplement();
    await click(byId('delivery-supplement-conclusion-fail'));
    await typeInto(byId('delivery-supplement-reason'), 'Retry failed');
    await click(byId('delivery-supplement-add-defect'));
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    expect(byId('delivery-supplement-validation').textContent).toContain(i18n.t('remote.supplement.invalidFormat'));
    await typeInto(byId('delivery-supplement-defect-title-0'), 'Retry bug');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);

    await typeInto(byId('delivery-supplement-bug-ids'), 'bad-uuid');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-supplement-bug-ids'), '11111111-1111-4111-8111-111111111111, 11111111-1111-4111-8111-111111111111');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-supplement-bug-ids'), '11111111-1111-4111-8111-111111111111\n22222222-2222-4222-8222-222222222222');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);

    await click(byId('delivery-supplement-conclusion-blocked'));
    await select('delivery-supplement-category', i18n.t('remote.pending.blockCategory.issue'));
    await typeInto(byId('delivery-supplement-block-issue'), 'not-an-issue');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(true);
    await typeInto(byId('delivery-supplement-block-issue'), '33333333-3333-4333-8333-333333333333');
    expect(byId('delivery-supplement-save').matches(':disabled')).toBe(false);
    await click(byId('delivery-supplement-save'));
    await act(async () => {});
    expect(save.mock.calls[0][0].delivery).toEqual({
      conclusion: 'blocked',
      reason: 'Retry failed',
      category: 'issue',
      blockIssueId: '33333333-3333-4333-8333-333333333333',
    });
  });
});
