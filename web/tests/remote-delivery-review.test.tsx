/** @vitest-environment jsdom */
import { act } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import type {
  ConversationWorkspaceVm, LocalDeliveryReviewVm, RemoteDeliveryOutcomeVm,
  RemoteQueuePreviewVm, StartRemoteTaskVm, SubmitLocalDeliveryVm,
} from '@/types';
import {
  byId, click, deferred, page, press, reads, renderPage, scope, select, typeInto,
} from './remote-task-board-fixture';

const preview = reads.previewRemoteQueuedTask;
const start = reads.startRemoteQueuedTask;
const projects = reads.getConversationWorkspaces;
const review = reads.reviewLocalDeliveryDefects;
const confirm = reads.confirmLocalDeliveryDefects;
const revoke = reads.revokeLocalDeliveryDefects;
const submit = reads.submitLocalDelivery;

const locator = { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId: 'two' };
const project: ConversationWorkspaceVm = { projectId: 'local-project', name: 'Repo', workspacePath: '' };
const readyPreview: RemoteQueuePreviewVm = {
  ...locator, goal: 'Check refunds', materials: [], requirements: [], feedback: null,
  content: 'task prompt body', canExecute: true,
};

function started(overrides: Partial<StartRemoteTaskVm> = {}): StartRemoteTaskVm {
  return {
    remoteTaskId: 'two', runId: 'run-1', runStatus: 'running', runOutcome: null,
    delivery: { revision: 1, conclusion: null, missingResult: false, manualOnly: false, editGeneration: 0, submission: null },
    ...overrides,
  };
}

const draftResult = started({
  runStatus: 'completed', runOutcome: 'success',
  delivery: { revision: 3, conclusion: 'fail', missingResult: false, manualOnly: false, editGeneration: 2, submission: null },
});

const acceptedDelivery: RemoteDeliveryOutcomeVm = {
  revision: 3, conclusion: 'fail', missingResult: false, manualOnly: false, editGeneration: 2,
  submission: { revision: 3, mode: 'explicit', state: 'accepted', step: 'conclusion' },
};

function reviewVm(overrides: Partial<LocalDeliveryReviewVm> = {}): LocalDeliveryReviewVm {
  return {
    handle: 'review-handle', remoteTaskId: 'two', revision: 3, editGeneration: 2, conclusion: 'fail',
    fields: [], attachments: [], defects: [], bugIds: [], bugIdCount: 0, confirmed: false, ...overrides,
  };
}

const defect = { ordinal: 0, title: 'Retry not handled', severity: 'critical' as const, foundStage: 'test' as const };

const richReview = reviewVm({
  fields: [{ key: 'summary', kind: 'text', value: 'Refund retry missing' }],
  reason: 'Retry path fails', note: 'Please cover timeout',
  blockCategory: 'issue', blockIssueId: 'GB-7',
  attachments: [{ field: 'report', name: 'evidence.png', bytes: 2048 }],
  defects: [defect],
  bugIds: ['bug-1'], bugIdCount: 1,
});

const sheet = () => byId('delivery-review-sheet');

async function startDraft(result: StartRemoteTaskVm = draftResult, supplement = '') {
  start.mockResolvedValue(result);
  await renderPage();
  await click(byId('remote-prepare-two'));
  await act(async () => {});
  await select('remote-queue-project', project.name);
  await select('remote-queue-agent', 'Agent A');
  if (supplement) await typeInto(byId('remote-queue-supplement'), supplement);
  await click(byId('remote-queue-start'));
}

async function openReview() {
  await click(byId('remote-result-review-submit'));
  await act(async () => {});
}

describe('local delivery defect review and submission', () => {
  beforeEach(() => {
    projects.mockResolvedValue([project]);
    preview.mockResolvedValue(readyPreview);
  });

  it('opens the review sheet from a draft without submission and renders its contents', async () => {
    review.mockResolvedValue(richReview);
    await startDraft();
    expect(byId('remote-result-review-submit').textContent).toContain(i18n.t('remote.result.reviewAction'));

    await openReview();
    expect(review).toHaveBeenCalledTimes(1);
    expect(review.mock.calls[0][0]).toEqual({ locator, revision: 3 });

    const content = sheet().textContent ?? '';
    expect(content).toContain(i18n.t('remote.delivery.reviewTitle'));
    expect(content).toContain(i18n.t('remote.pending.conclusionLabel'));
    expect(content).toContain(i18n.t('remote.pending.conclusion.fail'));
    expect(content).toContain('summary');
    expect(content).toContain('Refund retry missing');
    expect(content).toContain(i18n.t('remote.pending.fieldKind.text'));
    expect(content).toContain(i18n.t('remote.pending.reasonLabel'));
    expect(content).toContain('Retry path fails');
    expect(content).toContain(i18n.t('remote.pending.noteLabel'));
    expect(content).toContain('Please cover timeout');
    expect(content).toContain(i18n.t('remote.pending.blockCategory.issue'));
    expect(content).toContain('GB-7');
    expect(content).toContain(i18n.t('remote.pending.attachmentsLabel'));
    expect(content).toContain('report');
    expect(content).toContain('evidence.png');
    expect(content).toContain(formatSize(2048));
    expect(content).toContain(i18n.t('remote.pending.defectsLabel'));
    expect(content).toContain('#1');
    expect(content).toContain('Retry not handled');
    expect(content).toContain(i18n.t('remote.pending.defectSeverity.critical'));
    expect(content).toContain(i18n.t('remote.pending.foundStage.test'));
    expect(content).toContain(i18n.t('remote.pending.referencesLabel'));
    expect(content).toContain('bug-1');
  });

  it('requires confirmation before submitting with the confirmation handle and updates the result', async () => {
    review.mockResolvedValue(reviewVm({ defects: [defect] }));
    confirm.mockResolvedValue({ handle: 'review-handle', confirmed: true, revision: 3, editGeneration: 2 });
    const submitted = deferred<SubmitLocalDeliveryVm>();
    submit.mockReturnValueOnce(submitted.promise);
    await startDraft();
    await openReview();

    expect(byId('delivery-review-submit').matches(':disabled')).toBe(true);
    expect(byId('delivery-review-confirm').textContent).toContain(i18n.t('remote.delivery.confirmDefects'));
    expect(sheet().textContent).toContain(i18n.t('remote.delivery.confirmRequired'));

    await click(byId('delivery-review-confirm'));
    await act(async () => {});
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(confirm.mock.calls[0][0]).toEqual({ handle: 'review-handle' });
    expect(revoke).not.toHaveBeenCalled();
    expect(byId('delivery-review-submit').matches(':disabled')).toBe(false);
    expect(byId('delivery-review-confirm').textContent).toContain(i18n.t('remote.delivery.revokeDefects'));
    expect(sheet().textContent).not.toContain(i18n.t('remote.delivery.confirmRequired'));

    const pendingReadsBefore = reads.listLocalPendingSubmissions.mock.calls.length;
    await click(byId('delivery-review-submit'));
    expect(submit).toHaveBeenCalledTimes(1);
    expect(submit.mock.calls[0][0]).toEqual({
      locator, revision: 3, editGeneration: 2, confirmationHandle: 'review-handle',
    });
    const submitButton = byId('delivery-review-submit');
    expect(submitButton.matches(':disabled')).toBe(true);
    expect(submitButton.textContent).toContain(i18n.t('remote.delivery.submitting'));
    await click(submitButton);
    expect(submit).toHaveBeenCalledTimes(1);

    await act(async () => {
      submitted.resolve({ remoteTaskId: 'two', delivery: acceptedDelivery });
      await Promise.resolve();
    });
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-review-sheet"]')).toBeNull();
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultAccepted'));
    expect(reads.listLocalPendingSubmissions.mock.calls.length).toBeGreaterThan(pendingReadsBefore);
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();
  });

  it('revokes confirmation, disables submit again, and closing the review does not submit', async () => {
    review.mockResolvedValue(reviewVm({ defects: [defect], confirmed: true }));
    revoke.mockResolvedValue({ handle: 'review-handle', confirmed: false, revision: 3, editGeneration: 2 });
    await startDraft();
    await openReview();

    expect(byId('delivery-review-submit').matches(':disabled')).toBe(false);
    expect(byId('delivery-review-confirm').textContent).toContain(i18n.t('remote.delivery.revokeDefects'));

    await click(byId('delivery-review-confirm'));
    await act(async () => {});
    expect(revoke).toHaveBeenCalledTimes(1);
    expect(revoke.mock.calls[0][0]).toEqual({ handle: 'review-handle' });
    expect(confirm).not.toHaveBeenCalled();
    expect(byId('delivery-review-submit').matches(':disabled')).toBe(true);
    expect(byId('delivery-review-confirm').textContent).toContain(i18n.t('remote.delivery.confirmDefects'));

    await press(sheet(), 'Escape');
    expect(document.querySelector('[data-testid="delivery-review-sheet"]')).toBeNull();
    expect(byId('remote-queue-result')).toBeTruthy();
    expect(submit).not.toHaveBeenCalled();
  });

  it('shows localized confirm and submit failures without leaving the review sheet', async () => {
    review.mockResolvedValue(reviewVm({ defects: [defect] }));
    confirm.mockRejectedValueOnce({ code: 'delivery.authority_unavailable', params: {} });
    await startDraft();
    await openReview();

    await click(byId('delivery-review-confirm'));
    await act(async () => {});
    expect(byId('delivery-review-error').textContent).toContain(i18n.t('errors.delivery.authority_unavailable'));
    expect(byId('delivery-review-submit').matches(':disabled')).toBe(true);
    expect(byId('delivery-review-sheet')).toBeTruthy();

    confirm.mockResolvedValueOnce({ handle: 'review-handle', confirmed: true, revision: 3, editGeneration: 2 });
    await click(byId('delivery-review-confirm'));
    await act(async () => {});
    expect(document.querySelector('[data-testid="delivery-review-error"]')).toBeNull();
    expect(byId('delivery-review-submit').matches(':disabled')).toBe(false);

    submit.mockRejectedValueOnce({ code: 'delivery.confirmation_required', params: {} });
    review.mockResolvedValueOnce(reviewVm({ defects: [defect] }));
    await click(byId('delivery-review-submit'));
    await act(async () => {});
    expect(review).toHaveBeenCalledTimes(2);
    expect(document.querySelector('[data-testid="delivery-review-error"]')).toBeNull();
    expect(byId('delivery-review-submit').matches(':disabled')).toBe(true);
    expect(byId('delivery-review-confirm').textContent).toContain(i18n.t('remote.delivery.confirmDefects'));
    expect(byId('delivery-review-sheet')).toBeTruthy();
    expect(submit).toHaveBeenCalledTimes(1);
  });

  it('reloads a conflicting confirmation action into the current server state', async () => {
    review.mockResolvedValueOnce(reviewVm({ defects: [defect] }))
      .mockResolvedValueOnce(reviewVm({ defects: [defect], confirmed: true }));
    confirm.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await startDraft();
    await openReview();

    await click(byId('delivery-review-confirm'));
    await act(async () => {});
    expect(review).toHaveBeenCalledTimes(2);
    expect(document.querySelector('[data-testid="delivery-review-error"]')).toBeNull();
    expect(byId('delivery-review-confirm').textContent).toContain(i18n.t('remote.delivery.revokeDefects'));
    expect(byId('delivery-review-submit').matches(':disabled')).toBe(false);
  });

  it('marks the result stale and hides the entry when the draft is replaced', async () => {
    review.mockRejectedValueOnce({ code: 'delivery.conflict', params: {} });
    await startDraft();
    await openReview();
    expect(document.querySelector('[data-testid="delivery-review-sheet"]')).toBeNull();
    expect(byId('remote-result-stale').textContent).toContain(i18n.t('remote.delivery.staleResult'));
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();
  });

  it('preserves supplement text and result after closing the review sheet', async () => {
    review.mockResolvedValue(reviewVm());
    await startDraft(draftResult, 'Keep supplement');
    await openReview();
    await press(sheet(), 'Escape');
    expect(document.querySelector('[data-testid="delivery-review-sheet"]')).toBeNull();
    expect((byId('remote-queue-supplement') as HTMLTextAreaElement).value).toBe('Keep supplement');
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultDraft'));
  });

  it('hides the review action when the result already has a submission', async () => {
    await startDraft(started({
      runStatus: 'completed', runOutcome: 'success',
      delivery: acceptedDelivery,
    }));
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();
  });

  it('hides the review action when the result is missing a draft', async () => {
    await startDraft(started({
      runStatus: 'completed', runOutcome: 'success',
      delivery: { revision: 4, conclusion: null, missingResult: true, manualOnly: false, editGeneration: 1, submission: null },
    }));
    expect(document.querySelector('[data-testid="remote-result-review-submit"]')).toBeNull();
    expect(byId('remote-result-supplement')).toBeTruthy();
  });

  it('submits without a confirmation handle when no defects are proposed', async () => {
    review.mockResolvedValue(reviewVm({ handle: '', revision: 4, editGeneration: 4 }));
    submit.mockResolvedValue({ remoteTaskId: 'two', delivery: acceptedDelivery });
    await startDraft();
    await openReview();

    expect(document.querySelector('[data-testid="delivery-review-confirm"]')).toBeNull();
    expect(sheet().textContent).toContain(i18n.t('remote.delivery.noReferences'));
    expect(byId('delivery-review-submit').matches(':disabled')).toBe(false);

    await click(byId('delivery-review-submit'));
    await act(async () => {});
    expect(submit).toHaveBeenCalledTimes(1);
    expect(submit.mock.calls[0][0]).toEqual({ locator, revision: 4, editGeneration: 4 });
    expect(submit.mock.calls[0][0]).not.toHaveProperty('confirmationHandle');
    expect(document.querySelector('[data-testid="delivery-review-sheet"]')).toBeNull();
    expect(byId('remote-queue-result').textContent).toContain(i18n.t('remote.queue.resultAccepted'));
  });

  it('shows a localized review failure and retries into the draft', async () => {
    review.mockRejectedValueOnce({ code: 'delivery.unavailable', params: {} })
      .mockResolvedValueOnce(reviewVm({ conclusion: 'pass' }));
    await startDraft();
    await openReview();

    expect(sheet().textContent).toContain(i18n.t('remote.delivery.reviewFailed'));
    expect(sheet().textContent).toContain(i18n.t('errors.delivery.unavailable'));
    expect(byId('delivery-review-retry')).toBeTruthy();
    expect(document.querySelector('[data-testid="delivery-review-submit"]')).toBeNull();
    expect(review).toHaveBeenCalledTimes(1);

    await click(byId('delivery-review-retry'));
    await act(async () => {});
    expect(review).toHaveBeenCalledTimes(2);
    expect(review.mock.calls[1][0]).toEqual(review.mock.calls[0][0]);
    expect(sheet().textContent).toContain(i18n.t('remote.pending.conclusion.pass'));
    expect(document.querySelector('[data-testid="delivery-review-retry"]')).toBeNull();
    expect(byId('delivery-review-submit').matches(':disabled')).toBe(false);
  });
});
