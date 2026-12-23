/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type {
  LocalManualCheckVm, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery, RecordLocalManualCheckRequest,
} from '@/types';
import {
  byId, click, deferred, page, press, reads, renderPage, scope, space, typeInto, unmountPage,
} from './remote-task-board-fixture';

const pending = reads.listLocalPendingSubmissions;
const manualCheck = reads.recordLocalManualCheck;

const dialog = () => document.querySelector<HTMLElement>('[data-testid="manual-check-dialog"]');
const noteInput = () => byId('manual-check-note') as HTMLTextAreaElement;
const submitButton = () => byId('manual-check-submit') as HTMLButtonElement;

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

describe('local pending manual check', () => {
  it('shows manual check only on verify submission rows and opens the dialog with disabled empty submit', async () => {
    pending.mockImplementation(async query => {
      if (query.category === 'verify') return respond(query, [submission('verify-row'), corrupt('broken')]);
      if (query.category === 'revise') return respond(query, [submission('revise-row')]);
      return respond(query, [submission('continue-row')]);
    });
    await renderPage();
    const trigger = byId('local-pending-manual-check-verify-row');
    expect(trigger.textContent).toContain(i18n.t('remote.pending.manualCheckAction'));
    expect(document.querySelector('[data-testid="local-pending-manual-check-broken"]')).toBeNull();
    expect(document.querySelectorAll('[data-testid^="local-pending-manual-check-"]')).toHaveLength(1);

    await press(byId('local-pending-tab-revise'), 'Enter');
    expect(byId('local-pending-item-revise-row')).toBeTruthy();
    expect(document.querySelector('[data-testid="local-pending-manual-check-revise-row"]')).toBeNull();
    await press(byId('local-pending-tab-continue'), 'Enter');
    expect(byId('local-pending-item-continue-row')).toBeTruthy();
    expect(document.querySelector('[data-testid="local-pending-manual-check-continue-row"]')).toBeNull();
    await press(byId('local-pending-tab-verify'), 'Enter');

    await click(byId('local-pending-manual-check-verify-row'));
    const sheet = dialog();
    expect(sheet).not.toBeNull();
    expect(sheet!.textContent).toContain(i18n.t('remote.manualCheck.title'));
    expect(sheet!.textContent).toContain(i18n.t('remote.manualCheck.description'));
    expect(sheet!.textContent).toContain(i18n.t('remote.manualCheck.noteLabel'));
    expect(noteInput().placeholder).toBe(i18n.t('remote.manualCheck.notePlaceholder'));
    expect(noteInput().maxLength).toBe(-1);
    expect(submitButton().matches(':disabled')).toBe(true);
    expect(submitButton().textContent).toContain(i18n.t('remote.manualCheck.confirm'));
    await typeInto(noteInput(), 'Checked settlement log');
    expect(submitButton().matches(':disabled')).toBe(false);
    await typeInto(noteInput(), '中'.repeat(1366));
    expect(byId('manual-check-note-limit').textContent).toContain(i18n.t('remote.manualCheck.noteTooLong'));
    expect(submitButton().matches(':disabled')).toBe(true);
    await typeInto(noteInput(), 'Checked settlement log');
    expect(document.querySelector('[data-testid="manual-check-note-limit"]')).toBeNull();
    expect(submitButton().matches(':disabled')).toBe(false);
    expect(manualCheck).not.toHaveBeenCalled();
  });

  it.each<[string, { runtimeId?: string; registrationId?: string }]>([
    ['runtimeId', { runtimeId: '' }],
    ['registrationId', { registrationId: '' }],
  ])('does not show manual check when the pending page lacks %s', async (_field, override) => {
    pending.mockResolvedValueOnce({
      ...respond({ ...scope, category: 'verify', cursor: null }, [submission('blocked-row')]),
      ...override,
    });
    const { host } = await renderPage();
    expect(host.textContent).toContain(i18n.t('remote.pending.loadFailed'));
    expect(document.querySelector('[data-testid="local-pending-manual-check-blocked-row"]')).toBeNull();
    expect(byId('local-pending-retry')).toBeTruthy();
  });

  it('submits the exact request once, shows recording state, then closes and refreshes verify', async () => {
    let verifyReads = 0;
    pending.mockImplementation(async query => {
      if (query.category === 'verify') {
        verifyReads += 1;
        return respond(query, verifyReads === 1
          ? [submission('manual-row', {
            operationId: '10000000-0000-4000-8000-000000000201', revision: 4,
          })]
          : []);
      }
      return respond(query, []);
    });
    const response = deferred<LocalManualCheckVm>();
    manualCheck.mockReturnValueOnce(response.promise);
    await renderPage();
    expect(byId('local-pending-item-manual-row')).toBeTruthy();

    await click(byId('local-pending-manual-check-manual-row'));
    await typeInto(noteInput(), '  Checked the settlement log  ');
    await click(submitButton());

    expect(manualCheck).toHaveBeenCalledTimes(1);
    const request = manualCheck.mock.calls[0][0] as RecordLocalManualCheckRequest;
    expect(request).toEqual({
      locator: {
        workspaceId: space.id, bindingGeneration: scope.bindingGeneration, runtimeId: page.runtimeId,
        registrationId: page.registrationId, remoteTaskId: 'manual-row',
      },
      operationId: '10000000-0000-4000-8000-000000000201', revision: 4, note: 'Checked the settlement log',
    });
    const busy = submitButton();
    expect(busy.matches(':disabled')).toBe(true);
    expect(busy.textContent).toContain(i18n.t('remote.manualCheck.recording'));
    expect(byId('manual-check-cancel').matches(':disabled')).toBe(true);
    await click(busy);
    expect(manualCheck).toHaveBeenCalledTimes(1);
    await press(dialog()!, 'Escape');
    expect(dialog()).not.toBeNull();
    expect(verifyReads).toBe(1);

    await act(async () => response.resolve({
      remoteTaskId: 'manual-row', operationId: '10000000-0000-4000-8000-000000000201', revision: 4, recorded: true,
    }));
    expect(dialog()).toBeNull();
    expect(verifyReads).toBe(2);
    expect(pending.mock.calls.at(-1)![0]).toMatchObject({
      workspaceId: space.id, bindingGeneration: scope.bindingGeneration, category: 'verify', cursor: null,
    });
    expect(document.querySelector('[data-testid="local-pending-item-manual-row"]')).toBeNull();
    expect(byId('local-pending').textContent).toContain(i18n.t('remote.pending.empty'));
  });

  it.each<[string]>([
    ['delivery.authority_unavailable'],
    ['delivery.conflict'],
  ])('keeps the dialog open on %s, shows the localized error and allows retrying', async code => {
    pending.mockImplementation(async query => respond(query, query.category === 'verify' ? [submission('retry-row')] : []));
    const operationId = operationIdFor('retry-row');
    manualCheck
      .mockRejectedValueOnce({ code, params: {} })
      .mockResolvedValueOnce({ remoteTaskId: 'retry-row', operationId, revision: 2, recorded: true });
    await renderPage();
    await click(byId('local-pending-manual-check-retry-row'));
    await typeInto(noteInput(), 'Verified manually');
    await click(submitButton());
    await act(async () => {});

    const alert = byId('manual-check-error');
    expect(alert.getAttribute('role')).toBe('alert');
    expect(alert.textContent).toContain(i18n.t(`errors.${code}`));
    expect(dialog()).not.toBeNull();
    expect(noteInput().value).toBe('Verified manually');
    expect(submitButton().matches(':disabled')).toBe(false);
    expect(submitButton().textContent).toContain(i18n.t('remote.manualCheck.confirm'));
    expect(submitButton().textContent).not.toContain(i18n.t('remote.manualCheck.recording'));
    expect(manualCheck).toHaveBeenCalledTimes(1);

    await click(submitButton());
    await act(async () => {});
    expect(manualCheck).toHaveBeenCalledTimes(2);
    expect(manualCheck.mock.calls[1][0]).toEqual(manualCheck.mock.calls[0][0]);
    expect(dialog()).toBeNull();
    expect(pending.mock.calls.filter(([query]) => query.category === 'verify')).toHaveLength(2);
  });

  it('closes without requesting on cancel or Escape', async () => {
    pending.mockImplementation(async query => respond(query, query.category === 'verify' ? [submission('cancel-row')] : []));
    await renderPage();
    await click(byId('local-pending-manual-check-cancel-row'));
    await typeInto(noteInput(), 'Draft note');
    await click(byId('manual-check-cancel'));
    expect(dialog()).toBeNull();
    expect(manualCheck).not.toHaveBeenCalled();

    await click(byId('local-pending-manual-check-cancel-row'));
    await typeInto(noteInput(), 'Draft note');
    await press(dialog()!, 'Escape');
    expect(dialog()).toBeNull();
    expect(manualCheck).not.toHaveBeenCalled();
  });

  it('drops a late response after registration replacement', async () => {
    let boards = 0;
    reads.getRemoteTaskBoard.mockImplementation(async () => (++boards === 1 ? page : { ...page, registrationId: 'reg-b' }));
    pending.mockImplementation(async query => respond(query, [
      submission(query.registrationId === 'reg-b' ? 'new-row' : 'old-row'),
    ], { registrationId: query.registrationId ?? page.registrationId }));
    const call = deferred<LocalManualCheckVm>();
    manualCheck.mockReturnValueOnce(call.promise);
    const { host } = await renderPage();
    expect(byId('local-pending-item-old-row')).toBeTruthy();
    await click(byId('local-pending-manual-check-old-row'));
    await typeInto(noteInput(), 'Checked');
    await click(submitButton());
    expect(manualCheck).toHaveBeenCalledTimes(1);

    const refresh = host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('common.refresh')}"]`)!;
    await click(refresh);
    await act(async () => {});
    expect(document.querySelector('[data-testid="manual-check-dialog"]')).toBeNull();
    expect(byId('local-pending-item-new-row')).toBeTruthy();
    const verifyCalls = () => pending.mock.calls.filter(([query]) => query.category === 'verify').length;
    const before = verifyCalls();

    await act(async () => call.resolve({
      remoteTaskId: 'old-row', operationId: operationIdFor('old-row'), revision: 2, recorded: true,
    }));
    expect(verifyCalls()).toBe(before);
    expect(document.querySelector('[data-testid="manual-check-dialog"]')).toBeNull();
    expect(document.querySelector('[data-testid="manual-check-error"]')).toBeNull();
    expect(byId('local-pending-item-new-row')).toBeTruthy();
  });

  it('ignores a late response after unmount', async () => {
    pending.mockImplementation(async query => respond(query, query.category === 'verify' ? [submission('unmount-row')] : []));
    const call = deferred<LocalManualCheckVm>();
    manualCheck.mockReturnValueOnce(call.promise);
    await renderPage();
    await click(byId('local-pending-manual-check-unmount-row'));
    await typeInto(noteInput(), 'Checked');
    await click(submitButton());
    expect(manualCheck).toHaveBeenCalledTimes(1);
    const verifyCalls = () => pending.mock.calls.filter(([query]) => query.category === 'verify').length;
    const before = verifyCalls();

    await unmountPage();
    await act(async () => call.resolve({
      remoteTaskId: 'unmount-row', operationId: operationIdFor('unmount-row'), revision: 2, recorded: true,
    }));
    expect(verifyCalls()).toBe(before);
    expect(document.querySelector('[data-testid="manual-check-dialog"]')).toBeNull();
    expect(document.querySelector('[data-testid="manual-check-error"]')).toBeNull();
  });
});
