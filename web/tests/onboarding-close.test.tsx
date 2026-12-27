/** @vitest-environment jsdom */
import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { OnboardingGate } from '@/onboarding/OnboardingGate';
import { createBrowserSetupApi } from '@/onboarding/browser-fixture';
import type { SetupApi, SetupStatus } from '@/onboarding/types';
import type { MainWindowCloseOutcome } from '@/types';
import i18n from '@/i18n';

type CloseListener = (event: { preventDefault(): void }) => unknown;
type ExitListener = (event: { requestId: string }) => unknown;
const native = vi.hoisted(() => ({
  closeListeners: new Set<CloseListener>(),
  exitListeners: new Set<ExitListener>(),
  exitCancelledListeners: new Set<ExitListener>(),
  completeClose: vi.fn(async (): Promise<MainWindowCloseOutcome> => 'app-exiting'),
  resolveExit: vi.fn(async () => {}),
  updateExitPreparation: vi.fn<(input: { requestId: string; closeId: string; phase: 'saving' | 'awaiting-decision' }) => Promise<void>>(async () => {}),
  flushAll: vi.fn(async () => false),
  setup: vi.fn(),
}));
vi.mock('@/api', () => ({
  completeMainWindowClose: native.completeClose,
  resolveAppExit: native.resolveExit,
  updateAppExitPreparation: native.updateExitPreparation,
  openExternalUrl: vi.fn(),
  subscribeAppExitRequested: async (listener: ExitListener) => {
    native.exitListeners.add(listener);
    return () => native.exitListeners.delete(listener);
  },
  subscribeAppExitCancelled: async (listener: ExitListener) => {
    native.exitCancelledListeners.add(listener);
    return () => native.exitCancelledListeners.delete(listener);
  },
}));
vi.mock('@/api/shared', () => ({ isTauriRuntime: () => true, invokeCommand: async () => ({ owners: [] }) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {}, emitTo: async () => {} }));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    show: async () => {},
    onCloseRequested: async (listener: CloseListener) => {
      native.closeListeners.add(listener);
      return () => native.closeListeners.delete(listener);
    },
  }),
}));
vi.mock('@/components/workspace/files/file-content-store', () => ({ fileContentStore: { flushAll: native.flushAll } }));
vi.mock('@/onboarding/api', () => ({ setupApi: native.setup }));
vi.mock('@/App', () => ({ App: () => <div>Business application</div> }));
vi.mock('@/theme', () => ({ applyAppearance: vi.fn() }));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;
let api: SetupApi;
let status: SetupStatus;
beforeEach(async () => {
  await i18n.changeLanguage('en');
  vi.clearAllMocks();
  native.completeClose.mockReset().mockResolvedValue('app-exiting');
  native.updateExitPreparation.mockReset().mockResolvedValue(undefined);
  native.flushAll.mockReset().mockResolvedValue(false);
  api = createBrowserSetupApi();
  status = await api.status();
  status.state = { status: 'existing-install' };
  status.platform = 'windows';
  status.language = 'en';
  vi.spyOn(api, 'start').mockResolvedValue('generation-1');
  vi.spyOn(api, 'cancel');
  native.setup.mockResolvedValue(api);
  history.replaceState(null, '', '#/onboarding/defaults');
  host = document.createElement('div');
  host.id = 'root';
  document.body.append(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  expect(native.closeListeners.size).toBe(0);
  expect(native.exitListeners.size).toBe(0);
  expect(native.exitCancelledListeners.size).toBe(0);
  vi.restoreAllMocks();
});

async function render() {
  await act(async () => root.render(<OnboardingGate />));
  expect(host.textContent).toContain('Connect an Agent');
  expect(native.closeListeners.size).toBe(1);
  expect(native.exitListeners.size).toBe(1);
}
async function requestClose() {
  const event = { preventDefault: vi.fn() };
  const transactions: unknown[] = [];
  await act(async () => {
    for (const listener of native.closeListeners) transactions.push(listener(event));
  });
  expect(event.preventDefault).toHaveBeenCalledTimes(1);
  return { completed: Promise.all(transactions) };
}
async function requestExit(requestId: string) {
  const transactions: unknown[] = [];
  await act(async () => {
    for (const listener of native.exitListeners) transactions.push(listener({ requestId }));
  });
  return { completed: Promise.all(transactions) };
}
async function cancelExit(requestId: string) {
  await act(async () => {
    for (const listener of native.exitCancelledListeners) listener({ requestId });
  });
}
async function decide(label: string) {
  const button = [...document.body.querySelectorAll('button')].find((item) => item.textContent === label);
  expect(button).toBeDefined();
  await act(async () => button!.click());
}

it('ignores a pending exit snapshot that arrives after cancellation', async () => {
  await render();
  await cancelExit('expired');
  await requestExit('expired');
  expect(native.updateExitPreparation).not.toHaveBeenCalled();
  expect(native.flushAll).not.toHaveBeenCalled();
  native.flushAll.mockResolvedValue(true);
  const next = await requestExit('next');
  await next.completed;
  expect(native.resolveExit).toHaveBeenCalledWith({ requestId: 'next', decision: 'proceed' });
});

it('preserves unsaved files and the active setup run when native close is cancelled', async () => {
  await render();
  const closing = await requestClose();
  expect(native.flushAll).toHaveBeenCalledTimes(1);
  expect(document.body.querySelector('[role="alertdialog"]')).not.toBeNull();
  expect(native.completeClose).not.toHaveBeenCalled();
  expect(host.hasAttribute('inert')).toBe(true);
  await decide(i18n.t('common.cancelClose'));
  await closing.completed;
  expect(native.completeClose).not.toHaveBeenCalled();
  expect(api.cancel).not.toHaveBeenCalled();
  expect(host.hasAttribute('inert')).toBe(false);
  expect(host.textContent).toContain('Connect an Agent');
});

it('keeps input paused after the host accepts full exit and starts asynchronous cleanup', async () => {
  native.flushAll.mockResolvedValue(true);
  await render();
  const closing = await requestClose();
  await closing.completed;
  expect(native.completeClose).toHaveBeenCalledOnce();
  expect(host.hasAttribute('inert')).toBe(true);
});

it('shares one save and one completion across duplicate native close requests', async () => {
  let finishSave!: (saved: boolean) => void;
  native.flushAll.mockReturnValueOnce(new Promise((resolve) => { finishSave = resolve; }));
  await render();
  const first = await requestClose();
  const second = await requestClose();
  expect(native.flushAll).toHaveBeenCalledOnce();
  await act(async () => { finishSave(true); });
  await Promise.all([first.completed, second.completed]);
  expect(native.completeClose).toHaveBeenCalledOnce();
});

it('restores input when macOS finishes closing only the main window', async () => {
  status.platform = 'macos';
  native.completeClose.mockResolvedValue('window-closed');
  native.flushAll.mockResolvedValue(true);
  await render();
  const closing = await requestClose();
  await closing.completed;
  expect(native.completeClose).toHaveBeenCalledOnce();
  expect(host.hasAttribute('inert')).toBe(false);
});

it('restores the main window before the platform has loaded and accepts a later app exit', async () => {
  let loadStatus!: (value: SetupStatus) => void;
  vi.spyOn(api, 'status').mockReturnValueOnce(new Promise((resolve) => { loadStatus = resolve; }));
  native.completeClose.mockResolvedValueOnce('window-closed');
  native.flushAll.mockResolvedValue(true);
  await act(async () => root.render(<OnboardingGate />));
  expect(native.closeListeners.size).toBe(1);

  const closing = await requestClose();
  await closing.completed;
  expect(host.hasAttribute('inert')).toBe(false);

  status.platform = 'macos';
  await act(async () => loadStatus(status));
  const exiting = await requestExit('after-reopen');
  await exiting.completed;
  expect(native.resolveExit).toHaveBeenCalledWith({ requestId: 'after-reopen', decision: 'proceed' });
  expect(host.hasAttribute('inert')).toBe(true);
});

it('restores input after a native close is rejected and allows a retry', async () => {
  native.flushAll.mockResolvedValue(true);
  native.completeClose.mockRejectedValueOnce({ code: 'desktop-lifecycle.close-not-allowed', params: {} });
  await render();
  const rejected = await requestClose();
  await rejected.completed;
  expect(host.hasAttribute('inert')).toBe(false);

  const retry = await requestClose();
  await retry.completed;
  expect(native.completeClose).toHaveBeenCalledTimes(2);
  expect(host.hasAttribute('inert')).toBe(true);
});

it('keeps the app exit wording when platform information arrives during the save decision', async () => {
  let loadStatus!: (value: SetupStatus) => void;
  vi.spyOn(api, 'status').mockReturnValueOnce(new Promise((resolve) => { loadStatus = resolve; }));
  await act(async () => root.render(<OnboardingGate />));
  const exiting = await requestExit('app-exit-before-platform');

  status.platform = 'macos';
  await act(async () => loadStatus(status));
  expect(document.body.textContent).toContain(i18n.t('common.discardChangesAndExit'));
  await decide(i18n.t('common.cancelClose'));
  await exiting.completed;
  expect(native.resolveExit).toHaveBeenCalledWith({ requestId: 'app-exit-before-platform', decision: 'cancel' });
  expect(host.hasAttribute('inert')).toBe(false);
});

it.each(['exit-first', 'close-first'] as const)('uses the app exit intent when macOS requests both actions (%s)', async (order) => {
  status.platform = 'macos';
  native.completeClose.mockResolvedValue('window-closed');
  await render();

  const first = order === 'exit-first' ? await requestExit('app-exit') : await requestClose();
  const second = order === 'exit-first' ? await requestClose() : await requestExit('app-exit');
  expect(document.body.textContent).toContain(i18n.t('common.discardChangesAndExit'));
  await decide(i18n.t('common.discardChangesAndExit'));
  await Promise.all([first.completed, second.completed]);
  expect(native.flushAll).toHaveBeenCalledOnce();
  expect(native.completeClose).not.toHaveBeenCalled();
  expect(native.resolveExit).toHaveBeenCalledWith({ requestId: 'app-exit', decision: 'proceed' });
  expect(host.hasAttribute('inert')).toBe(true);
});

it('retries the existing save transaction before completing native close', async () => {
  native.flushAll.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  await render();
  const closing = await requestClose();
  expect(native.completeClose).not.toHaveBeenCalled();
  await decide(i18n.t('common.retrySave'));
  await closing.completed;
  expect(native.flushAll).toHaveBeenCalledTimes(2);
  expect(native.completeClose).toHaveBeenCalledTimes(1);
});

it('requires an explicit discard before closing after a save failure', async () => {
  await render();
  const closing = await requestClose();
  expect(native.completeClose).not.toHaveBeenCalled();
  await decide(i18n.t('common.discardChangesAndExit'));
  await closing.completed;
  expect(native.completeClose).toHaveBeenCalledTimes(1);
});

it('answers native app exit only after the user cancels or accepts the save failure', async () => {
  await render();
  const cancelled = await requestExit('exit-cancel');
  expect(native.flushAll).toHaveBeenCalledTimes(1);
  expect(native.resolveExit).not.toHaveBeenCalled();
  await decide(i18n.t('common.cancelClose'));
  await cancelled.completed;
  expect(native.resolveExit).toHaveBeenCalledWith({ requestId: 'exit-cancel', decision: 'cancel' });
  expect(api.cancel).not.toHaveBeenCalled();
  const accepted = await requestExit('exit-discard');
  await decide(i18n.t('common.discardChangesAndExit'));
  await accepted.completed;
  expect(native.resolveExit).toHaveBeenLastCalledWith({ requestId: 'exit-discard', decision: 'proceed' });
  expect(native.completeClose).not.toHaveBeenCalled();
});

it('shows the quit decision only after the host has brought back the hidden macOS main window', async () => {
  status.platform = 'macos';
  native.completeClose.mockResolvedValue('window-closed');
  native.flushAll.mockResolvedValueOnce(true);
  await render();
  await (await requestClose()).completed;

  let showMain!: () => void;
  const mainVisible = new Promise<void>((resolve) => { showMain = resolve; });
  native.updateExitPreparation.mockImplementation(async ({ phase }) => {
    if (phase === 'awaiting-decision') await mainVisible;
  });
  const exiting = await requestExit('hidden-main');
  expect(document.body.querySelector('[role="alertdialog"]')).toBeNull();
  expect(native.updateExitPreparation).toHaveBeenLastCalledWith({
    requestId: 'hidden-main', closeId: expect.any(String), phase: 'awaiting-decision',
  });
  await act(async () => { showMain(); });
  expect(document.body.querySelector('[role="alertdialog"]')).not.toBeNull();
  await decide(i18n.t('common.cancelClose'));
  await exiting.completed;
  expect(host.hasAttribute('inert')).toBe(false);
});

it('releases input on a timed-out quit while a write is pending and ignores its late result', async () => {
  let finishSave!: (saved: boolean) => void;
  native.flushAll.mockReturnValueOnce(new Promise((resolve) => { finishSave = resolve; }));
  await render();
  const expired = await requestExit('expired');
  expect(host.hasAttribute('inert')).toBe(true);
  try {
    await cancelExit('expired');
    expect(host.hasAttribute('inert')).toBe(false);
    await expired.completed;

    const next = await requestExit('next');
    await cancelExit('expired');
    await act(async () => { finishSave(true); });
    expect(host.hasAttribute('inert')).toBe(true);
    expect(document.body.querySelector('[role="alertdialog"]')).not.toBeNull();
    expect(native.resolveExit).not.toHaveBeenCalled();
    await decide(i18n.t('common.cancelClose'));
    await next.completed;
    expect(native.resolveExit).toHaveBeenCalledExactlyOnceWith({ requestId: 'next', decision: 'cancel' });
  } finally {
    await act(async () => { finishSave(false); });
  }
});

it('reuses the close scope when retrying a failed app-exit save', async () => {
  status.platform = 'macos';
  native.flushAll.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  await render();
  const exiting = await requestExit('retry-exit');
  const closeId = native.updateExitPreparation.mock.calls[0]![0].closeId;
  await decide(i18n.t('common.retrySave'));
  await exiting.completed;
  expect(native.updateExitPreparation.mock.calls.map(([input]) => input)).toEqual(
    ['saving', 'awaiting-decision', 'saving'].map(phase => ({ requestId: 'retry-exit', closeId, phase })),
  );
  expect(native.flushAll).toHaveBeenCalledTimes(2);
  expect(native.resolveExit).toHaveBeenCalledExactlyOnceWith({ requestId: 'retry-exit', decision: 'proceed' });
});

it('resumes input after the host cannot show the exit decision', async () => {
  native.updateExitPreparation.mockImplementation(async ({ phase }) => {
    if (phase === 'awaiting-decision') throw { code: 'desktop-lifecycle.exit-decision-window-unavailable', params: {} };
  });
  await render();
  await (await requestExit('cannot-reveal')).completed;
  expect(document.body.querySelector('[role="alertdialog"]')).toBeNull();
  expect(host.hasAttribute('inert')).toBe(false);
  expect(native.resolveExit).toHaveBeenCalledExactlyOnceWith({ requestId: 'cannot-reveal', decision: 'cancel' });

  native.flushAll.mockResolvedValueOnce(true);
  await (await requestExit('save-succeeded')).completed;
  expect(native.resolveExit).toHaveBeenLastCalledWith({ requestId: 'save-succeeded', decision: 'proceed' });
  expect(native.updateExitPreparation).toHaveBeenLastCalledWith({ requestId: 'save-succeeded', closeId: expect.any(String), phase: 'saving' });
});

it('keeps the same close guard and pending decision while switching to the business app', async () => {
  await render();
  const closing = await requestClose();
  const closeListener = [...native.closeListeners][0];
  let finishStatus!: (value: SetupStatus) => void;
  vi.spyOn(api, 'status').mockReturnValueOnce(new Promise((resolve) => { finishStatus = resolve; }));
  await act(async () => {
    history.replaceState(null, '', '#/settings');
    window.dispatchEvent(new HashChangeEvent('hashchange'));
  });
  expect(native.closeListeners.size).toBe(1);
  expect([...native.closeListeners][0]).toBe(closeListener);
  expect(document.body.querySelector('[role="alertdialog"]')).not.toBeNull();
  await act(async () => finishStatus(status));
  // React.lazy must settle before leaving act, including the dynamically imported app.
  await act(async () => { await vi.dynamicImportSettled(); });
  expect(host.textContent).toContain('Business application');
  expect([...native.closeListeners][0]).toBe(closeListener);
  await decide(i18n.t('common.cancelClose'));
  await closing.completed;
  expect(native.completeClose).not.toHaveBeenCalled();
});

it('uses macOS window-close wording while app exit still uses exit wording', async () => {
  status.platform = 'macos';
  await render();
  const closing = await requestClose();
  expect(document.body.textContent).toContain(i18n.t('common.discardChangesAndClose'));
  await decide(i18n.t('common.cancelClose'));
  await closing.completed;
  const exiting = await requestExit('mac-exit');
  expect(document.body.textContent).toContain(i18n.t('common.discardChangesAndExit'));
  await decide(i18n.t('common.cancelClose'));
  await exiting.completed;
});
