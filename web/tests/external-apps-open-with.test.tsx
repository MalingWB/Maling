/** @vitest-environment jsdom */
import { act } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot } from 'react-dom/client';
import { ContextMenu, ContextMenuContent, ContextMenuTrigger } from '@/components/ui/context-menu';
import { TooltipProvider } from '@/components/ui/tooltip';
import { OpenWithMenuItem } from '@/components/workspace/files/OpenWithMenuItem';
import {
  MAX_INLINE_APPS,
  externalAppsStore,
  orderExternalApps,
  splitInlineApps,
  useExternalApps,
} from '@/lib/external-apps-store';
import type { ExternalAppEntryVm } from '@/types';
import '@/i18n';

const api = vi.hoisted(() => ({
  list: vi.fn(),
  preferences: vi.fn(),
  open: vi.fn(),
  openDefault: vi.fn(),
}));
vi.mock('@/api', () => ({
  listExternalApps: api.list,
  getExternalAppPreferences: api.preferences,
  openWithExternalApp: api.open,
  openFileWithSystemApp: api.openDefault,
  // The executable's own icon is read lazily; the menu shows the shipped marks here.
  externalAppIcon: vi.fn().mockResolvedValue(null),
}));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const app = (id: string, overrides: Partial<ExternalAppEntryVm> = {}): ExternalAppEntryVm => ({
  id, label: id.toUpperCase(), iconKey: id, available: true, executable: `C:/bin/${id}.exe`, launch: 'goto', builtin: true, hidden: false, ...overrides,
});

describe('external apps store ordering', () => {
  it('puts the last-used app first, then the explicit order, then catalog order, skipping hidden and unavailable', () => {
    const entries = [app('vscode'), app('cursor', { available: false }), app('zed'), app('trae', { hidden: true }), app('kiro')];
    const ordered = orderExternalApps(entries, { hidden: [], order: ['kiro'], custom: [] }, 'zed');
    expect(ordered.map((entry) => entry.id)).toEqual(['zed', 'kiro', 'vscode']);
  });

  it('keeps every app inline up to the limit and moves the rest behind the overflow trigger', () => {
    const six = ['a', 'b', 'c', 'd', 'e', 'f'].map((id) => app(id));
    expect(MAX_INLINE_APPS).toBe(6);
    expect(splitInlineApps(six.slice(0, 5))).toEqual({ inline: six.slice(0, 5), overflow: [] });
    expect(splitInlineApps(six).inline).toHaveLength(5);
    expect(splitInlineApps(six).overflow).toEqual([six[5]]);
  });

  it('loads once for concurrent consumers and remembers the last-used app across sessions', async () => {
    externalAppsStore.resetForTests();
    localStorage.clear();
    api.list.mockResolvedValue([app('vscode'), app('zed')]);
    api.preferences.mockResolvedValue({ hidden: [], order: [], custom: [] });
    api.open.mockResolvedValue(undefined);
    const target = { projectId: 'p', workspacePath: null, canonicalPath: 'D:/repo/a.ts', externalAccessToken: null };

    const [first, second] = await Promise.all([externalAppsStore.ensure(), externalAppsStore.ensure()]);
    expect(first).toBe(second);
    expect(api.list).toHaveBeenCalledTimes(1);
    // Within the TTL the cached snapshot is reused without another detection.
    await externalAppsStore.ensure();
    expect(api.list).toHaveBeenCalledTimes(1);

    await externalAppsStore.openWith('zed', target);
    expect(api.open).toHaveBeenCalledWith({ ...target, appId: 'zed' });
    expect(externalAppsStore.ordered().map((entry) => entry.id)).toEqual(['zed', 'vscode']);
    expect(JSON.parse(localStorage.getItem('gold-band:external-apps-last-used') ?? '{}')).toEqual({ schemaVersion: 1, appId: 'zed' });

    const failure = { code: 'workspace-file.external-app-launch-failed', params: {} };
    api.open.mockRejectedValueOnce(failure);
    await expect(externalAppsStore.openWith('vscode', target)).rejects.toBe(failure);
    expect(externalAppsStore.getSnapshot().lastUsedAppId).toBe('zed');
  });

  it('reports a failed detection as an error snapshot instead of throwing', async () => {
    externalAppsStore.resetForTests();
    api.list.mockRejectedValueOnce({ code: 'workspace-file.external-app-unavailable', params: {} });
    api.preferences.mockResolvedValue({ hidden: [], order: [], custom: [] });
    const snapshot = await externalAppsStore.ensure();
    expect(snapshot.status).toBe('error');
    expect(snapshot.error).toBe('workspace-file.external-app-unavailable');
    expect(externalAppsStore.ordered()).toEqual([]);
  });
});

describe('open-with menu row', () => {
  const target = { projectId: 'p', workspacePath: null, canonicalPath: 'D:/repo/src/a.ts', externalAccessToken: null, line: 12, column: 3 };

  async function openMenu(onError = vi.fn(), onCustomize?: () => void) {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    await act(async () => root.render(
      <TooltipProvider>
        <ContextMenu>
          <ContextMenuTrigger asChild><button data-tab="true">Tab</button></ContextMenuTrigger>
          <ContextMenuContent>
            <OpenWithMenuItem target={target} onError={onError} onCustomize={onCustomize} />
          </ContextMenuContent>
        </ContextMenu>
      </TooltipProvider>,
    ));
    await act(async () => { host.querySelector('[data-tab]')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2, clientX: 10, clientY: 10 })); });
    await act(async () => { await Promise.resolve(); });
    return { host, root, onError };
  }

  beforeEach(() => {
    externalAppsStore.resetForTests();
    localStorage.clear();
    api.open.mockReset().mockResolvedValue(undefined);
    api.openDefault.mockReset().mockResolvedValue(undefined);
  });

  afterEach(() => { document.body.replaceChildren(); });

  it('renders the last-used app first with a dot, up to five icons plus an overflow trigger, each a named menu item', async () => {
    api.list.mockResolvedValue(['a', 'b', 'c', 'd', 'e', 'f', 'g'].map((id) => app(id)));
    api.preferences.mockResolvedValue({ hidden: [], order: [], custom: [] });
    api.open.mockImplementation(async (input: { appId: string }) => { externalAppsStore.recordLastUsed(input.appId); });
    const { host, root, onError } = await openMenu();
    try {
      await act(async () => { await externalAppsStore.ensure(); });
      await act(async () => { await Promise.resolve(); });
      const row = host.parentElement!.querySelector('[data-open-with-row="true"]');
      expect(row).not.toBeNull();
      const inline = Array.from(row!.querySelectorAll<HTMLElement>('[data-open-with-app]'));
      expect(inline.map((item) => item.getAttribute('data-open-with-app'))).toEqual(['a', 'b', 'c', 'd', 'e']);
      expect(inline.every((item) => item.getAttribute('role') === 'menuitem' && item.getAttribute('aria-label') === item.getAttribute('data-open-with-app')!.toUpperCase())).toBe(true);
      expect(row!.querySelector('[data-open-with-more="true"]')).not.toBeNull();
      expect(row!.querySelector('[data-open-with-last-used="true"]')).toBeNull();
      // Brand substrate keeps the icon legible on both themes.
      expect(row!.querySelectorAll('[data-open-with-substrate="true"]')).toHaveLength(5);

      await act(async () => inline[2]!.click());
      expect(api.open).toHaveBeenCalledWith({ ...target, appId: 'c' });
      expect(onError.mock.calls).toEqual([]);
      expect(externalAppsStore.getSnapshot().lastUsedAppId).toBe('c');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('degrades to a single default-app item when no editor is detected and still opens with the system app', async () => {
    api.list.mockResolvedValue([]);
    api.preferences.mockResolvedValue({ hidden: [], order: [], custom: [] });
    const { host, root } = await openMenu();
    try {
      await act(async () => { await externalAppsStore.ensure(); });
      await act(async () => { await Promise.resolve(); });
      const menu = host.parentElement!;
      expect(menu.querySelector('[data-open-with-row="true"]')).toBeNull();
      const fallback = menu.querySelector<HTMLElement>('[data-open-with-default="true"]');
      expect(fallback).not.toBeNull();
      expect(fallback!.getAttribute('role')).toBe('menuitem');
      await act(async () => fallback!.click());
      expect(api.openDefault).toHaveBeenCalledWith({ projectId: 'p', workspacePath: null, canonicalPath: 'D:/repo/src/a.ts', externalAccessToken: null });
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('reports stable error codes and surfaces the customize entry in the overflow list', async () => {
    api.list.mockResolvedValue([app('vscode', { label: 'Visual Studio Code' })]);
    api.preferences.mockResolvedValue({ hidden: [], order: [], custom: [] });
    api.open.mockRejectedValueOnce({ code: 'workspace-file.external-app-launch-failed', params: {} });
    const onCustomize = vi.fn();
    const onError = vi.fn();
    const { host, root } = await openMenu(onError, onCustomize);
    try {
      await act(async () => { await externalAppsStore.ensure(); });
      await act(async () => { await Promise.resolve(); });
      const menu = host.parentElement!;
      const vscode = menu.querySelector<HTMLElement>('[data-open-with-app="vscode"]');
      expect(vscode!.getAttribute('aria-label')).toBe('Visual Studio Code');
      expect(vscode!.querySelector('img')?.getAttribute('aria-hidden')).toBe('true');
      // Hover names the app through the shared tooltip (non-interactive, pointer-events-none).
      await act(async () => { vscode!.dispatchEvent(new MouseEvent('pointermove', { bubbles: true })); vscode!.focus(); });
      await act(async () => { await Promise.resolve(); });
      expect(document.body.textContent).toContain('Visual Studio Code');

      // The overflow trigger is a submenu: open it before any item selection closes the menu.
      const more = menu.querySelector<HTMLElement>('[data-open-with-more="true"]')!;
      expect(more.getAttribute('aria-label')).toBeTruthy();
      more.focus();
      await act(async () => { more.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true })); });
      await act(async () => { await Promise.resolve(); });
      const subItems = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).map((item) => item.textContent?.trim());
      expect(subItems).toContain('Visual Studio Code');
      expect(subItems).toContain('用默认应用打开');
      expect(subItems).toContain('自定义…');
      await act(async () => { document.querySelectorAll<HTMLElement>('[role="menuitem"]')[Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).findIndex((item) => item.textContent?.trim() === '自定义…')]!.click(); });
      expect(onCustomize).toHaveBeenCalledTimes(1);

      // Re-open: a failing launch reports the stable backend code to the surface.
      await act(async () => { host.querySelector('[data-tab]')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2, clientX: 10, clientY: 10 })); });
      await act(async () => { await Promise.resolve(); });
      await act(async () => { host.parentElement!.querySelector<HTMLElement>('[data-open-with-app="vscode"]')!.click(); });
      expect(onError).toHaveBeenCalledWith('workspace-file.external-app-launch-failed');
    } finally {
      await act(async () => root.unmount());
    }
  });
});
