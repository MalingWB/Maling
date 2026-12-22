/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import type {
  LocalPendingDraftQuery, LocalPendingDraftVm, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery,
} from '@/types';
import {
  byId, click, deferred, page, press, reads, renderPage, scope, space, unavailable,
} from './remote-task-board-fixture';

const pending = reads.listLocalPendingSubmissions;
const draft = reads.getLocalPendingDraft;
const sheet = () => byId('local-pending-draft-sheet');

type SubmissionItem = Extract<LocalPendingItemVm, { kind: 'submission' }>;

function submission(remoteTaskId: string, overrides: Partial<SubmissionItem> = {}): LocalPendingItemVm {
  return {
    kind: 'submission', remoteTaskId, operationId: `10000000-0000-4000-8000-${remoteTaskId.length
      .toString(16).padStart(12, '0')}`, updatedAt: 1_757_379_600, revision: 2, mode: 'explicit', state: 'unknown',
    step: 'conclusion', ...overrides,
  };
}

function respond(query: LocalPendingQuery, items: LocalPendingItemVm[], options: {
  nextCursor?: string | null;
  registrationId?: string;
} = {}): LocalPendingPageVm {
  return {
    workspaceId: query.workspaceId, bindingGeneration: query.bindingGeneration, runtimeId: page.runtimeId,
    registrationId: options.registrationId ?? page.registrationId, category: query.category,
    items, nextCursor: options.nextCursor ?? null,
  };
}

function draftFor(query: LocalPendingDraftQuery, overrides: Partial<LocalPendingDraftVm> = {}): LocalPendingDraftVm {
  return {
    remoteTaskId: query.remoteTaskId,
    revision: query.revision,
    editGeneration: 0,
    manualOnly: false,
    operation: {
      operationId: query.operationId,
      revision: query.revision,
      mode: 'explicit',
      state: 'unknown',
      step: query.step,
      ...(query.step === 'upload' && query.field !== undefined ? { field: query.field } : {}),
      ...(query.step === 'create_defect' && query.ordinal !== undefined ? { ordinal: query.ordinal } : {}),
    },
    conclusion: 'pass',
    fields: [],
    attachments: [],
    defects: [],
    bugIds: [],
    bugIdCount: 0,
    ...overrides,
  };
}

describe('local pending draft viewer', () => {
  it('shows view only on readable rows and queries the draft with the full operation identity', async () => {
    pending.mockImplementation(async query => respond(query, [
      submission('conclusion-row', {
        operationId: '10000000-0000-4000-8000-000000000011', revision: 5, state: 'unknown', step: 'conclusion',
      }),
      submission('upload-row', {
        operationId: '10000000-0000-4000-8000-000000000012', revision: 3, state: 'intent', step: 'upload', field: 'report',
      }),
      submission('defect-row', {
        operationId: '10000000-0000-4000-8000-000000000013', revision: 4, state: 'ready', step: 'create_defect', ordinal: 1,
      }),
      { kind: 'corrupt', remoteTaskId: 'broken-row', updatedAt: 1_757_379_600 },
    ]));
    draft.mockImplementation(async query => draftFor(query));
    await renderPage();
    expect(byId('local-pending-view-conclusion-row')).toBeTruthy();
    expect(byId('local-pending-view-upload-row')).toBeTruthy();
    expect(byId('local-pending-view-defect-row')).toBeTruthy();
    expect(document.querySelector('[data-testid="local-pending-view-broken-row"]')).toBeNull();

    await click(byId('local-pending-view-upload-row'));
    expect(draft).toHaveBeenCalledTimes(1);
    expect(draft.mock.calls[0][0]).toEqual({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, registrationId: page.registrationId,
      remoteTaskId: 'upload-row', operationId: '10000000-0000-4000-8000-000000000012',
      revision: 3, step: 'upload', field: 'report',
    });
    expect(sheet().textContent).toContain(i18n.t('remote.pending.draftTitle'));
    await press(sheet(), 'Escape');
    expect(document.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();

    await click(byId('local-pending-view-conclusion-row'));
    expect(draft).toHaveBeenCalledTimes(2);
    expect(draft.mock.calls[1][0]).toEqual({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, registrationId: page.registrationId,
      remoteTaskId: 'conclusion-row', operationId: '10000000-0000-4000-8000-000000000011',
      revision: 5, step: 'conclusion',
    });
    await press(sheet(), 'Escape');

    await click(byId('local-pending-view-defect-row'));
    expect(draft).toHaveBeenCalledTimes(3);
    expect(draft.mock.calls[2][0]).toEqual({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, registrationId: page.registrationId,
      remoteTaskId: 'defect-row', operationId: '10000000-0000-4000-8000-000000000013',
      revision: 4, step: 'create_defect', ordinal: 1,
    });
  });

  it('renders a complete read-only draft with loading state and no write controls', async () => {
    pending.mockImplementation(async query => respond(query, [
      submission('rich-row', {
        operationId: '10000000-0000-4000-8000-000000000021', revision: 7, state: 'intent', step: 'upload', field: 'report',
      }),
    ]));
    const request = deferred<LocalPendingDraftVm>();
    draft.mockReturnValueOnce(request.promise);
    await renderPage();
    await click(byId('local-pending-view-rich-row'));
    expect(draft).toHaveBeenCalledTimes(1);
    expect(sheet().textContent).toContain(i18n.t('remote.pending.draftTitle'));
    expect(sheet().textContent).toContain(i18n.t('remote.pending.draftLoading'));

    const rich: LocalPendingDraftVm = {
      remoteTaskId: 'rich-row',
      revision: 7,
      editGeneration: 2,
      manualOnly: true,
      operation: {
        operationId: '10000000-0000-4000-8000-000000000021', revision: 7, mode: 'explicit', state: 'intent',
        step: 'upload', field: 'report',
      },
      conclusion: 'fail',
      reason: 'Reason detail',
      note: 'Reviewer note',
      blockCategory: 'issue',
      blockIssueId: 'GB-88',
      fields: [
        { key: 'discrepancy_count', kind: 'number', value: '3' },
        { key: 'summary', kind: 'text', value: 'Cross-store settlement check' },
        { key: 'evidence', kind: 'file', value: 'evidence.log' },
        { key: 'policy', kind: 'material', value: 'Refund policy' },
      ],
      attachments: [
        { field: 'report', name: 'statement-summary.html', bytes: 4096 },
        { field: 'log', name: 'trace.log', bytes: 1500 },
      ],
      defects: [
        { ordinal: 0, title: 'Missing post-midnight refund', severity: 'critical', foundStage: 'test' },
        { ordinal: 1, title: 'Timezone label uses UTC', severity: 'minor', foundStage: 'production' },
      ],
      bugIds: ['BUG-1', 'BUG-2'],
      bugIdCount: 5,
    };
    await act(async () => request.resolve(rich));

    const content = sheet().textContent ?? '';
    expect(content).not.toContain(i18n.t('remote.pending.draftLoading'));
    expect(content).toContain(i18n.t('remote.pending.state.intent'));
    expect(content).toContain(`${i18n.t('remote.pending.step.upload')} (report)`);
    expect(content).toContain(i18n.t('remote.pending.revision', { revision: 7 }));
    expect(content).toContain(i18n.t('remote.pending.conclusionLabel'));
    expect(content).toContain(i18n.t('remote.pending.conclusion.fail'));
    expect(content).toContain(i18n.t('remote.pending.reasonLabel'));
    expect(content).toContain('Reason detail');
    expect(content).toContain(i18n.t('remote.pending.blockCategory.issue'));
    expect(content).toContain('GB-88');
    expect(content).toContain(i18n.t('remote.pending.noteLabel'));
    expect(content).toContain('Reviewer note');
    expect(content).toContain(i18n.t('remote.pending.fieldsLabel'));
    for (const field of rich.fields) {
      expect(content).toContain(field.key);
      expect(content).toContain(i18n.t(`remote.pending.fieldKind.${field.kind}`));
      expect(content).toContain(field.value);
    }
    expect(content).toContain(i18n.t('remote.pending.attachmentsLabel'));
    for (const attachment of rich.attachments) {
      expect(content).toContain(attachment.field);
      expect(content).toContain(attachment.name);
      expect(content).toContain(formatSize(attachment.bytes));
    }
    expect(content).toContain(i18n.t('remote.pending.defectsLabel'));
    expect(content).toContain('#1');
    expect(content).toContain('#2');
    for (const defect of rich.defects) {
      expect(content).toContain(defect.title);
      expect(content).toContain(i18n.t(`remote.pending.defectSeverity.${defect.severity}`));
      expect(content).toContain(i18n.t(`remote.pending.foundStage.${defect.foundStage}`));
    }
    expect(content).toContain(i18n.t('remote.pending.referencesLabel'));
    for (const bugId of rich.bugIds) expect(content).toContain(bugId);
    expect(content).toContain(i18n.t('remote.pending.referencesMore', { count: 5, shown: 2 }));

    const buttons = [...sheet().querySelectorAll('button')];
    expect(buttons).toHaveLength(1);
    expect(buttons[0].textContent).toContain(i18n.t('common.close'));
    expect(sheet().querySelectorAll('input, textarea, select')).toHaveLength(0);
    expect(draft).toHaveBeenCalledTimes(1);

    await press(sheet(), 'Escape');
    expect(document.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();
    expect(byId('local-pending-item-rich-row')).toBeTruthy();
    expect(draft).toHaveBeenCalledTimes(1);
  });

  it('shows a localized failure and recovers after retrying the same draft', async () => {
    pending.mockImplementation(async query => respond(query, [
      submission('retry-row', {
        operationId: '10000000-0000-4000-8000-000000000022', revision: 2, step: 'conclusion',
      }),
    ]));
    draft
      .mockRejectedValueOnce({ code: 'multica.network-failed', params: { message: 'offline' } })
      .mockImplementationOnce(async query => draftFor(query, {
        conclusion: 'pass',
        fields: [{ key: 'summary', kind: 'text', value: 'Recovered draft' }],
      }));
    await renderPage();
    await click(byId('local-pending-view-retry-row'));
    await act(async () => {});
    const content = sheet().textContent ?? '';
    expect(content).toContain(i18n.t('remote.pending.draftFailed'));
    expect(content).toContain(i18n.t('errors.multica.network-failed', { message: 'offline' }));
    expect(byId('local-pending-draft-retry')).toBeTruthy();
    expect(draft).toHaveBeenCalledTimes(1);

    await click(byId('local-pending-draft-retry'));
    await act(async () => {});
    expect(draft).toHaveBeenCalledTimes(2);
    expect(draft.mock.calls[1][0]).toEqual(draft.mock.calls[0][0]);
    expect(sheet().textContent).toContain('Recovered draft');
    expect(sheet().textContent).toContain(i18n.t('remote.pending.conclusion.pass'));
    expect(document.querySelector('[data-testid="local-pending-draft-retry"]')).toBeNull();
  });

  it.each<[string, unknown, string]>([
    ['unavailable', unavailable, 'remote.pending.unavailable'],
    ['corrupt', { code: 'delivery.corrupt', params: {} }, 'remote.pending.corrupt'],
  ])('shows %s and retries into the draft', async (_name, error, key) => {
    pending.mockImplementation(async query => respond(query, [
      submission('failed-row', {
        operationId: '10000000-0000-4000-8000-000000000023', revision: 2, step: 'conclusion',
      }),
    ]));
    draft.mockRejectedValueOnce(error).mockImplementationOnce(async query => draftFor(query, { conclusion: 'pass' }));
    await renderPage();
    await click(byId('local-pending-view-failed-row'));
    await act(async () => {});
    expect(sheet().textContent).toContain(i18n.t(key));
    await click(byId('local-pending-draft-retry'));
    await act(async () => {});
    expect(draft).toHaveBeenCalledTimes(2);
    expect(sheet().textContent).toContain(i18n.t('remote.pending.conclusion.pass'));
  });

  it('closes the draft and reloads the active category first page once on conflict', async () => {
    pending
      .mockImplementationOnce(async query => respond(query, [
        submission('old-row', {
          operationId: '10000000-0000-4000-8000-000000000024', revision: 2, step: 'conclusion',
        }),
      ], { nextCursor: 'p1' }))
      .mockImplementation(async query => respond(query, [
        submission('fresh-row', {
          operationId: '10000000-0000-4000-8000-000000000025', revision: 2, step: 'conclusion',
        }),
      ]));
    const conflict = deferred<LocalPendingDraftVm>();
    draft.mockReturnValueOnce(conflict.promise);
    await renderPage();
    expect(pending).toHaveBeenCalledTimes(1);
    await click(byId('local-pending-view-old-row'));
    await act(async () => conflict.reject({ code: 'delivery.conflict', params: {} }));

    expect(document.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();
    expect(pending).toHaveBeenCalledTimes(2);
    expect(pending.mock.calls[1][0]).toMatchObject({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify', cursor: null,
    });
    expect(byId('local-pending-item-fresh-row')).toBeTruthy();
    expect(document.querySelector('[data-testid="local-pending-item-old-row"]')).toBeNull();
    expect(draft).toHaveBeenCalledTimes(1);
  });

  it('enters workspace inaccessible when the draft read is denied', async () => {
    pending.mockImplementation(async query => respond(query, [
      submission('auth-row', {
        operationId: '10000000-0000-4000-8000-000000000026', revision: 2, step: 'conclusion',
      }),
    ]));
    draft.mockRejectedValueOnce({ code: 'multica.auth-failed', params: {} });
    const { host } = await renderPage();
    await click(byId('local-pending-view-auth-row'));
    await act(async () => {});
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.workspaceInaccessible'));
    expect(host.querySelector('[data-testid="local-pending"]')).toBeNull();
    expect(document.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();
  });

  it('enters the login-invalidated state and hides the draft and list on token-invalid', async () => {
    pending.mockImplementation(async query => respond(query, [
      submission('token-row', {
        operationId: '10000000-0000-4000-8000-000000000027', revision: 2, step: 'conclusion',
      }),
    ]));
    draft.mockRejectedValueOnce({ code: 'multica.token-invalid', params: {} });
    const { host } = await renderPage();
    await click(byId('local-pending-view-token-row'));
    await act(async () => {});
    expect(host.textContent).toContain(i18n.t('remote.taskManagement.authInvalidated.title'));
    expect(host.querySelector('[data-testid="local-pending"]')).toBeNull();
    expect(host.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();
  });

  it('does not reveal a late draft response after the sheet is closed', async () => {
    pending.mockImplementation(async query => respond(query, [
      submission('late-row', {
        operationId: '10000000-0000-4000-8000-000000000028', revision: 2, step: 'conclusion',
      }),
    ]));
    const late = deferred<LocalPendingDraftVm>();
    draft.mockReturnValueOnce(late.promise);
    await renderPage();
    await click(byId('local-pending-view-late-row'));
    expect(sheet().textContent).toContain(i18n.t('remote.pending.draftLoading'));
    await press(sheet(), 'Escape');
    expect(document.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();
    await act(async () => late.resolve(draftFor(draft.mock.calls[0][0], {
      conclusion: 'fail',
      fields: [{ key: 'summary', kind: 'text', value: 'Late secret' }],
    })));
    expect(document.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();
    expect(document.body.textContent).not.toContain('Late secret');
  });

  it('ignores a late failure from a previous item after opening another draft', async () => {
    pending.mockImplementation(async query => respond(query, [
      submission('first-row', {
        operationId: '10000000-0000-4000-8000-000000000029', revision: 2, step: 'conclusion',
      }),
      submission('second-row', {
        operationId: '10000000-0000-4000-8000-000000000030', revision: 2, step: 'conclusion',
      }),
    ]));
    const late = deferred<LocalPendingDraftVm>();
    draft
      .mockReturnValueOnce(late.promise)
      .mockImplementationOnce(async query => draftFor(query, {
        conclusion: 'pass',
        fields: [{ key: 'summary', kind: 'text', value: 'Second draft' }],
      }));
    await renderPage();
    await click(byId('local-pending-view-first-row'));
    await click(byId('local-pending-view-second-row'));
    await act(async () => {});
    expect(sheet().textContent).toContain('Second draft');
    expect(pending).toHaveBeenCalledTimes(1);
    await act(async () => late.reject({ code: 'delivery.conflict', params: {} }));
    expect(sheet().textContent).toContain('Second draft');
    expect(sheet().textContent).not.toContain(i18n.t('remote.pending.draftFailed'));
    expect(pending).toHaveBeenCalledTimes(1);
    expect(draft).toHaveBeenCalledTimes(2);
  });

  it('closes the open draft and reloads on a replacement registration after runtime-offline', async () => {
    let boards = 0;
    reads.getRemoteTaskBoard.mockImplementation(async () => (++boards === 1 ? page : { ...page, registrationId: 'reg-b' }));
    pending
      .mockImplementationOnce(async query => respond(query, [
        submission('one-row', {
          operationId: '10000000-0000-4000-8000-000000000031', revision: 2, step: 'conclusion',
        }),
      ]))
      .mockImplementation(async query => respond(query, [
        submission('two-row', {
          operationId: '10000000-0000-4000-8000-000000000032', revision: 2, step: 'conclusion',
        }),
      ], { registrationId: 'reg-b' }));
    draft.mockRejectedValueOnce({ code: 'multica.runtime-offline', params: {} });
    const { host } = await renderPage();
    expect(byId('local-pending-item-one-row')).toBeTruthy();
    await click(byId('local-pending-view-one-row'));
    await act(async () => {});
    expect(document.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();
    expect(host.textContent).toContain(i18n.t('remote.board.unavailable'));
    expect(byId('remote-board-retry')).toBeTruthy();

    await click(byId('remote-board-retry'));
    await act(async () => {});
    expect(byId('local-pending-item-two-row')).toBeTruthy();
    expect(host.querySelector('[data-testid="local-pending-item-one-row"]')).toBeNull();
    expect(pending).toHaveBeenLastCalledWith(expect.objectContaining({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify', cursor: null,
      registrationId: 'reg-b',
    }));
  });
});
