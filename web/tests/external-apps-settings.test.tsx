/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { ExternalAppsSettings, splitForSettings } from '@/components/settings/ExternalAppsSettings';
import { externalAppsStore } from '@/lib/external-apps-store';
import type { CustomExternalAppVm, ExternalAppEntryVm, ExternalAppPreferencesVm } from '@/types';

const api = vi.hoisted(() => ({
  listExternalApps: vi.fn(),
  getExternalAppPreferences: vi.fn(),
  saveExternalAppPreferences: vi.fn(),
  pickExternalAppExecutable: vi.fn(),
  externalAppIcon: vi.fn(),
  openWithExternalApp: vi.fn(),
}));

vi.mock('@/api', () => api);

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const entry = (id: string, label: string, available: boolean, builtin = true, executable = `D:\\Apps\\${id}.exe`): ExternalAppEntryVm => ({
  id, label, iconKey: builtin ? 'jetbrains' : '', available, executable: available ? executable : null, launch: 'goto', builtin, hidden: false,
});

const SUBLIME: CustomExternalAppVm = { id: 'custom-sublime', label: 'Sublime Text', executable: 'D:\\Tools\\subl.exe', argumentTemplate: '{file}' };
const ENTRIES = [
  entry('vscode', 'Visual Studio Code', true),
  entry('idea', 'IntelliJ IDEA', true),
  entry('pycharm', 'PyCharm', true),
  entry('zed', 'Zed', false),
  entry('kiro', 'Kiro', false),
];
const PREFERENCES: ExternalAppPreferencesVm = { hidden: ['pycharm'], order: ['idea', 'vscode'], custom: [SUBLIME] };

let preferences: ExternalAppPreferencesVm;

/** The backend re-detects after every save, so custom commands appear as entries named by their id. */
const detection = () => [
  ...ENTRIES.map((e) => ({ ...e, hidden: preferences.hidden.includes(e.id) })),
  ...preferences.custom.map((custom) => ({ ...entry(custom.id, custom.label, true, false, custom.executable), hidden: preferences.hidden.includes(custom.id) })),
];

beforeEach(() => {
  externalAppsStore.resetForTests();
  preferences = structuredClone(PREFERENCES);
  api.listExternalApps.mockImplementation(async () => detection());
  api.getExternalAppPreferences.mockImplementation(async () => preferences);
  api.saveExternalAppPreferences.mockImplementation(async (input: ExternalAppPreferencesVm) => {
    preferences = { ...input, custom: input.custom.map((custom) => (custom.id ? custom : { ...custom, id: `custom-${custom.label.toLowerCase().replace(/\s+/g, '-')}` })) };
    return preferences;
  });
  api.externalAppIcon.mockResolvedValue(null);
  api.pickExternalAppExecutable.mockResolvedValue(null);
});
afterEach(() => { document.body.replaceChildren(); vi.clearAllMocks(); });

async function render() {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  await act(async () => root.render(<TooltipProvider><ExternalAppsSettings /></TooltipProvider>));
  await until(() => host.querySelectorAll('[data-external-app]').length > 0);
  return { host, unmount: () => act(async () => root.unmount()) };
}

async function until(condition: () => boolean, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs;
  while (!condition()) {
    if (Date.now() > deadline) throw new Error('condition not reached');
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
  }
}

const rowIds = (host: HTMLElement, list: 'detected' | 'undetected') => Array.from(
  host.querySelector(list === 'detected' ? '[data-external-apps-list]' : '[data-external-apps-undetected]')?.querySelectorAll('[data-external-app]') ?? [],
).map((row) => row.getAttribute('data-external-app'));

it('places detected apps in the user’s order, folds undetected ones away, and keeps hidden apps in place', async () => {
  const { host, unmount } = await render();
  try {
    expect(rowIds(host, 'detected')).toEqual(['idea', 'vscode', 'pycharm', 'custom-sublime']);
    expect(host.querySelector('[data-external-app="pycharm"] [data-external-app-visible]')?.getAttribute('data-external-app-visible')).toBe('false');
    // Undetected built-ins are not listed until the user unfolds them.
    expect(rowIds(host, 'undetected')).toEqual([]);
    await act(async () => { host.querySelector<HTMLElement>('[data-external-apps-undetected-toggle]')!.click(); });
    await until(() => rowIds(host, 'undetected').length === 2);
    expect(rowIds(host, 'undetected')).toEqual(['zed', 'kiro']);
    // Hiding keeps the app in the main list and in the order; it simply leaves the menu.
    const vscodeSwitch = host.querySelector<HTMLElement>('[data-external-app="vscode"] [role="switch"]')!;
    await act(async () => { vscodeSwitch.click(); });
    await until(() => api.saveExternalAppPreferences.mock.calls.length === 1);
    expect(api.saveExternalAppPreferences.mock.calls[0][0]).toMatchObject({ hidden: ['pycharm', 'vscode'], order: ['idea', 'vscode'] });
    await until(() => host.querySelector('[data-external-app="vscode"] [data-external-app-visible]')?.getAttribute('data-external-app-visible') === 'false');
    expect(rowIds(host, 'detected')).toEqual(['idea', 'vscode', 'pycharm', 'custom-sublime']);
  } finally {
    await unmount();
  }
});

it('moves an app with the arrows and saves the whole visible sequence, custom apps included', async () => {
  const { host, unmount } = await render();
  try {
    const ideaUp = host.querySelector<HTMLButtonElement>('[data-external-app="idea"] [data-external-app-move="up"]')!;
    expect(ideaUp.disabled).toBe(true);
    await act(async () => { host.querySelector<HTMLButtonElement>('[data-external-app="vscode"] [data-external-app-move="down"]')!.click(); });
    await until(() => api.saveExternalAppPreferences.mock.calls.length === 1);
    expect(api.saveExternalAppPreferences.mock.calls[0][0].order).toEqual(['idea', 'pycharm', 'vscode', 'custom-sublime']);
    await until(() => rowIds(host, 'detected')[1] === 'pycharm');
    expect(rowIds(host, 'detected')).toEqual(['idea', 'pycharm', 'vscode', 'custom-sublime']);
  } finally {
    await unmount();
  }
});

it('adds a custom command straight from the platform picker: the picked executable is the command', async () => {
  api.pickExternalAppExecutable.mockResolvedValue({ path: 'C:\\Windows\\System32\\notepad.exe', label: '记事本' });
  const { host, unmount } = await render();
  try {
    await act(async () => { host.querySelector<HTMLButtonElement>('[data-external-app-add]')!.click(); });
    await until(() => api.saveExternalAppPreferences.mock.calls.length === 1);
    expect(api.pickExternalAppExecutable.mock.calls[0][0]).toBe('settings.externalApps.executableFilter');
    expect(api.saveExternalAppPreferences.mock.calls[0][0].custom).toEqual([
      SUBLIME,
      { id: '', label: '记事本', executable: 'C:\\Windows\\System32\\notepad.exe', argumentTemplate: '{file}' },
    ]);
    // Re-detection lists the new command with the switch and the remove action, like any other app.
    await until(() => rowIds(host, 'detected').includes('custom-记事本'));
    expect(host.querySelector('[data-external-app="custom-记事本"] [data-external-app-remove]')?.getAttribute('data-external-app-remove')).toBe('custom-记事本');
    expect(host.querySelector('[data-external-app="vscode"] [data-external-app-remove]')).toBeNull();
    // Cancelling the picker adds nothing.
    api.pickExternalAppExecutable.mockResolvedValue(null);
    await act(async () => { host.querySelector<HTMLButtonElement>('[data-external-app-add]')!.click(); });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 100)); });
    expect(api.saveExternalAppPreferences.mock.calls.length).toBe(1);
    expect(host.querySelector<HTMLButtonElement>('[data-external-app-add]')!.disabled).toBe(false);
  } finally {
    await unmount();
  }
});

it('removes a custom command and its order and hidden entries with it', async () => {
  const { host, unmount } = await render();
  try {
    await act(async () => { host.querySelector<HTMLButtonElement>('[data-external-app-remove="custom-sublime"]')!.click(); });
    await until(() => api.saveExternalAppPreferences.mock.calls.length === 1);
    expect(api.saveExternalAppPreferences.mock.calls[0][0]).toEqual({ hidden: ['pycharm'], order: ['idea', 'vscode'], custom: [] });
    await until(() => !rowIds(host, 'detected').includes('custom-sublime'));
  } finally {
    await unmount();
  }
});

it('splits the list the way the menu can show it', () => {
  const entries = [...ENTRIES, entry('custom-sublime', 'Sublime Text', true, false, 'D:\\Tools\\subl.exe')];
  const { detected, undetected } = splitForSettings(entries, { hidden: [], order: ['custom-sublime'], custom: [] });
  expect(detected.map((app) => app.id)).toEqual(['custom-sublime', 'vscode', 'idea', 'pycharm']);
  expect(undetected.map((app) => app.id)).toEqual(['zed', 'kiro']);
});
