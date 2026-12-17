/** @vitest-environment jsdom */
import { emit } from '@tauri-apps/api/event';
import { clearMocks, mockIPC, mockWindows } from '@tauri-apps/api/mocks';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { browserPreviewState } from '@/api/browserState';
import * as client from '@/api/client';
import { AppProviders } from '@/components/AppProviders';
import i18n from '@/i18n';
import { UPDATE_STATUS_EVENT } from '@/lib/app-events';
import type { AppBootstrapVm, UpdateStatusVm } from '@/types';

const idle: UpdateStatusVm = { status: 'idle', background: false };
const ready: UpdateStatusVm = {
  status: 'ready', background: true,
  update: { currentVersion: '1.0.0', version: '1.1.0' },
};
let host: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
let previous: string;
let bootstrap: AppBootstrapVm;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  mockWindows('main');
  mockIPC(() => undefined, { shouldMockEvents: true });
  vi.spyOn(client, 'getRuntimeApi').mockReturnValue(browserApi);
  vi.spyOn(browserApi, 'getSystemFonts').mockResolvedValue([]);
  bootstrap = { ...await browserApi.getAppBootstrap(), updateStatus: idle };
  vi.spyOn(browserApi, 'getAppBootstrap').mockResolvedValue(bootstrap);
  vi.spyOn(browserApi, 'getUpdateStatus').mockResolvedValue(idle);
  previous = location.href;
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  history.replaceState(null, '', previous);
  clearMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function openApp(path: string) {
  history.replaceState(null, '', path);
  await act(async () => root.render(<AppProviders><App /></AppProviders>));
}

function button(key: string) {
  const found = Array.from(document.querySelectorAll('button')).find(element => element.textContent === i18n.t(key));
  expect(found, key).toBeDefined();
  return found!;
}

function titleAction() {
  return host.querySelector<HTMLButtonElement>('[data-titlebar-update-action]')?.dataset.titlebarUpdateAction;
}

it('provides the check phase and error detail used by the desktop update view in preview', async () => {
  const previousStatus = browserPreviewState.getUpdateStatus();
  try {
    const result = await browserApi.checkUpdateManual();
    expect(result.error?.params).toMatchObject({ phase: 'check', detail: expect.any(String) });
  } finally {
    browserPreviewState.setUpdateStatus(previousStatus);
  }
});

it('recovers an update staged while the initial bootstrap snapshot was in flight', async () => {
  let finish!: (snapshot: AppBootstrapVm) => void;
  vi.mocked(browserApi.getAppBootstrap).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  await openApp('/tasks');
  vi.mocked(browserApi.getUpdateStatus).mockResolvedValue(ready);
  await act(async () => emit(UPDATE_STATUS_EVENT, ready));
  await act(async () => finish(bootstrap));
  expect(titleAction()).toBe('ready');
  expect(browserApi.getUpdateStatus).toHaveBeenCalledTimes(1);
});

it('keeps the staged package visible when a manual check replies after recovery', async () => {
  let finish!: (status: UpdateStatusVm) => void;
  const check = vi.spyOn(browserApi, 'checkUpdateManual').mockReturnValue(new Promise(resolve => { finish = resolve; }));
  await openApp('/settings');
  await act(async () => {
    button('settings.tabs.advanced').dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
  });
  await act(async () => button('settings.updater.checkNow').click());
  expect(check).toHaveBeenCalledTimes(1);
  await act(async () => emit(UPDATE_STATUS_EVENT, ready));
  expect(titleAction()).toBe('ready');
  await act(async () => finish({ status: 'not-available', background: false }));
  expect(titleAction()).toBe('ready');
  expect(button('settings.updater.action.ready').disabled).toBe(false);
});

it('ignores late checking events once the staged package is ready', async () => {
  await openApp('/tasks');
  await act(async () => emit(UPDATE_STATUS_EVENT, ready));
  expect(titleAction()).toBe('ready');
  await act(async () => emit(UPDATE_STATUS_EVENT, { status: 'checking', background: true }));
  expect(titleAction()).toBe('ready');
});

it('keeps the staged package when a workspace selection returns an old snapshot', async () => {
  vi.mocked(browserApi.getAppBootstrap).mockResolvedValueOnce({ ...bootstrap, needsWorkspace: true });
  let finish!: (snapshot: AppBootstrapVm) => void;
  const choose = vi.spyOn(browserApi, 'chooseWorkspace').mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  await openApp('/tasks');
  await act(async () => button('common.selectWorkspace').click());
  expect(choose).toHaveBeenCalledTimes(1);
  await act(async () => emit(UPDATE_STATUS_EVENT, ready));
  expect(titleAction()).toBe('ready');
  await act(async () => finish({ ...bootstrap, repoRoot: 'C:/new/workspace', needsWorkspace: false }));
  expect(titleAction()).toBe('ready');
  expect(browserApi.getUpdateStatus).toHaveBeenCalledTimes(1);
});

it('retains the persisted release from bootstrap when the raw updater is still idle', async () => {
  vi.mocked(browserApi.getAppBootstrap).mockResolvedValueOnce({ ...bootstrap, updateStatus: { ...idle, update: ready.update } });
  await openApp('/tasks');
  expect(titleAction()).toBe('available');
});

it('keeps a live download ahead of a delayed status read after subscription', async () => {
  let finish!: (status: UpdateStatusVm) => void;
  vi.mocked(browserApi.getUpdateStatus).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  await openApp('/tasks');
  expect(browserApi.getUpdateStatus).toHaveBeenCalledTimes(1);
  await act(async () => emit(UPDATE_STATUS_EVENT, { ...ready, status: 'downloading' }));
  expect(titleAction()).toBe('downloading');
  await act(async () => finish({ ...ready, status: 'available' }));
  expect(titleAction()).toBe('downloading');
});
