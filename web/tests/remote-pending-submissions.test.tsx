/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type {
  ContinuedSubmissionVm, ContinueLocalSubmissionRequest, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery,
} from '@/types';
import {
  byId, click, deferred, group, localTask, other, page, press, reads, renderPage, scope, select, space, typeInto, unavailable,
} from './remote-task-board-fixture';

const pending = reads.listLocalPendingSubmissions;
const continueSubmission = reads.continueLocalPendingSubmission;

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

  it('shows continue only on ready continue rows and completes the operation with refresh', async () => {
    const uploadOperationId = '10000000-0000-4000-8000-000000000101';
    const defectOperationId = '10000000-0000-4000-8000-000000000102';
    const uploadItem = submission('upload-row', {
      operationId: uploadOperationId, revision: 3, state: 'ready', step: 'upload', field: 'report',
    });
    const defectItem = submission('defect-row', {
      operationId: defectOperationId, revision: 4, state: 'ready', step: 'create_defect', ordinal: 1,
    });
    let continueReads = 0;
    pending.mockImplementation(async query => {
      if (query.category === 'verify') {
        return respond(query, { items: [
          submission('verify-ready', { state: 'ready', step: 'conclusion' }),
          submission('verify-intent', { state: 'intent', step: 'upload', field: 'report' }),
        ] });
      }
      if (query.category === 'revise') return respond(query, { items: [] });
      continueReads += 1;
      if (continueReads === 1) return respond(query, { items: [uploadItem, defectItem], nextCursor: 'c1' });
      if (continueReads === 2) return respond(query, { items: [defectItem] });
      return respond(query, { items: [submission('done-row', { state: 'accepted', step: 'conclusion', revision: 5 })] });
    });
    const uploadCall = deferred<ContinuedSubmissionVm>();
    continueSubmission.mockReturnValueOnce(uploadCall.promise);
    await renderPage();
    expect(byId('local-pending-item-verify-ready')).toBeTruthy();
    expect(document.querySelector('[data-testid^="local-pending-continue-"]')).toBeNull();

    await press(byId('local-pending-tab-continue'), 'Enter');
    expect(byId('local-pending-continue-upload-row')).toBeTruthy();
    expect(byId('local-pending-continue-defect-row')).toBeTruthy();
    await click(byId('local-pending-continue-upload-row'));
    expect(continueSubmission).toHaveBeenCalledTimes(1);
    const uploadRequest = continueSubmission.mock.calls[0][0] as ContinueLocalSubmissionRequest;
    expect(uploadRequest).toEqual({
      locator: {
        workspaceId: space.id, bindingGeneration: scope.bindingGeneration, runtimeId: page.runtimeId,
        registrationId: page.registrationId, remoteTaskId: 'upload-row',
      },
      operationId: uploadOperationId, revision: 3, step: 'upload', field: 'report',
    });
    expect(uploadRequest).not.toHaveProperty('ordinal');
    const busyUpload = byId('local-pending-continue-upload-row');
    expect(busyUpload.matches(':disabled')).toBe(true);
    expect(busyUpload.textContent).toContain(i18n.t('remote.pending.continuing'));
    expect(byId('local-pending-continue-defect-row').matches(':disabled')).toBe(true);
    await click(busyUpload);
    expect(continueSubmission).toHaveBeenCalledTimes(1);

    await act(async () => uploadCall.resolve({
      remoteTaskId: 'upload-row', revision: 4, mode: 'explicit', state: 'accepted', step: 'upload', field: 'report',
    }));
    const continueQueries = () => pending.mock.calls.map(([query]) => query).filter(query => query.category === 'continue');
    expect(continueQueries()).toHaveLength(2);
    expect(continueQueries()[1]).toMatchObject({ cursor: null });
    expect(byId('local-pending-item-defect-row')).toBeTruthy();
    expect(document.querySelector('[data-testid="local-pending-item-upload-row"]')).toBeNull();
    expect(byId('local-pending-continue-defect-row').matches(':disabled')).toBe(false);
    expect(byId('local-pending-item-defect-row').textContent).not.toContain(i18n.t('remote.pending.continuing'));

    const defectCall = deferred<ContinuedSubmissionVm>();
    continueSubmission.mockReturnValueOnce(defectCall.promise);
    await click(byId('local-pending-continue-defect-row'));
    expect(continueSubmission).toHaveBeenCalledTimes(2);
    const defectRequest = continueSubmission.mock.calls[1][0] as ContinueLocalSubmissionRequest;
    expect(defectRequest).toEqual({
      locator: {
        workspaceId: space.id, bindingGeneration: scope.bindingGeneration, runtimeId: page.runtimeId,
        registrationId: page.registrationId, remoteTaskId: 'defect-row',
      },
      operationId: defectOperationId, revision: 4, step: 'create_defect', ordinal: 1,
    });
    expect(defectRequest).not.toHaveProperty('field');
    await act(async () => defectCall.resolve({
      remoteTaskId: 'defect-row', revision: 5, mode: 'explicit', state: 'accepted', step: 'create_defect', ordinal: 1,
    }));
    expect(byId('local-pending-item-done-row')).toBeTruthy();
    expect(continueQueries()).toHaveLength(3);
    expect(continueQueries()[2]).toMatchObject({ cursor: null });
  });

  it('shows a localized continue failure, keeps rows visible and clears the error on category switch', async () => {
    pending.mockImplementation(async query => respond(query, {
      items: query.category === 'continue'
        ? [submission('retry-row', {
          operationId: '10000000-0000-4000-8000-000000000111', revision: 4, state: 'ready', step: 'conclusion',
        })]
        : [],
    }));
    continueSubmission.mockRejectedValueOnce({ code: 'delivery.authority_unavailable', params: {} });
    const { host } = await renderPage();
    await press(byId('local-pending-tab-continue'), 'Enter');
    const continueQueries = () => pending.mock.calls.map(([query]) => query).filter(query => query.category === 'continue');
    expect(continueQueries()).toHaveLength(1);
    await click(byId('local-pending-continue-retry-row'));
    const alert = byId('local-pending-continue-error');
    expect(alert.getAttribute('role')).toBe('alert');
    expect(alert.textContent).toContain(i18n.t('errors.delivery.authority_unavailable'));
    expect(continueQueries()).toHaveLength(1);
    expect(host.querySelectorAll('[data-testid^="local-pending-item-"]')).toHaveLength(1);
    expect(byId('local-pending-item-retry-row')).toBeTruthy();
    const button = byId('local-pending-continue-retry-row');
    expect(button.matches(':disabled')).toBe(false);
    expect(button.textContent).toContain(i18n.t('remote.pending.continueAction'));
    expect(button.textContent).not.toContain(i18n.t('remote.pending.continuing'));

    await press(byId('local-pending-tab-verify'), 'Enter');
    expect(document.querySelector('[data-testid="local-pending-continue-error"]')).toBeNull();
    await press(byId('local-pending-tab-continue'), 'Enter');
    expect(byId('local-pending-item-retry-row')).toBeTruthy();
    expect(document.querySelector('[data-testid="local-pending-continue-error"]')).toBeNull();
  });

  it('rejects a pending first page without a runtimeId', async () => {
    pending.mockResolvedValueOnce({ ...respond({ ...scope, category: 'verify', cursor: null }, { items: [] }), runtimeId: '' });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(byId('local-pending-retry')).toBeTruthy();
  });

  it('rejects a continuation page from another runtime', async () => {
    pending
      .mockImplementationOnce(async query => respond(query, { items: [submission('one')], nextCursor: 'p1' }))
      .mockImplementationOnce(async query => ({ ...respond(query, { items: [submission('two')] }), runtimeId: 'runtime-b' }));
    const { host } = await renderPage();
    expect(byId('local-pending-item-one')).toBeTruthy();
    await click(byId('local-pending-more'));
    expect(host.textContent).toContain(i18n.t('remote.pending.unavailable'));
    expect(host.querySelector('[data-testid="local-pending-item-one"]')).toBeNull();
  });

  it('keeps a failure for the initiating tab when the response arrives after switching tabs', async () => {
    pending.mockImplementation(async query => respond(query, {
      items: query.category === 'continue'
        ? [submission('late-row', {
          operationId: '10000000-0000-4000-8000-000000000121', revision: 4, state: 'ready', step: 'create_defect', ordinal: 0,
        })]
        : [],
    }));
    const call = deferred<ContinuedSubmissionVm>();
    continueSubmission.mockReturnValueOnce(call.promise);
    await renderPage();
    await press(byId('local-pending-tab-continue'), 'Enter');
    await click(byId('local-pending-continue-late-row'));
    await press(byId('local-pending-tab-verify'), 'Enter');
    await act(async () => call.reject({ code: 'delivery.verification.unverified', params: {} }));
    expect(document.querySelector('[data-testid="local-pending-continue-error"]')).toBeNull();
    await press(byId('local-pending-tab-continue'), 'Enter');
    const alert = byId('local-pending-continue-error');
    expect(alert.textContent).toContain(i18n.t('errors.delivery.verification.unverified'));
    expect(byId('local-pending-continue-late-row').matches(':disabled')).toBe(false);
  });

  it('invalidates only the initiating tab when continuation succeeds after switching tabs', async () => {
    let continueReads = 0;
    pending.mockImplementation(async query => {
      if (query.category === 'continue') {
        continueReads += 1;
        return respond(query, { items: [submission('tab-row', {
          operationId: '10000000-0000-4000-8000-000000000122', revision: 4, state: 'ready', step: 'conclusion',
        })] });
      }
      return respond(query, { items: [] });
    });
    const call = deferred<ContinuedSubmissionVm>();
    continueSubmission.mockReturnValueOnce(call.promise);
    await renderPage();
    await press(byId('local-pending-tab-continue'), 'Enter');
    await click(byId('local-pending-continue-tab-row'));
    await press(byId('local-pending-tab-verify'), 'Enter');
    const verifyReads = () => pending.mock.calls.filter(([query]) => query.category === 'verify').length;
    const before = verifyReads();
    await act(async () => call.resolve({
      remoteTaskId: 'tab-row', revision: 5, mode: 'explicit', state: 'accepted', step: 'conclusion',
    }));
    expect(verifyReads()).toBe(before);
    expect(continueReads).toBe(1);
    await press(byId('local-pending-tab-continue'), 'Enter');
    expect(continueReads).toBe(2);
    expect(byId('local-pending-item-tab-row')).toBeTruthy();
  });
});
