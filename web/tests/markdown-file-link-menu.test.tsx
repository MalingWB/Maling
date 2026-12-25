/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Markdown, MarkdownResourceLinkProvider, type MarkdownResourceLinkHandler } from '@/components/prompt-kit/markdown';
import { externalAppsStore } from '@/lib/external-apps-store';
import { pathPositionSuffix } from '@/components/prompt-kit/markdown-link-menu';
import { TooltipProvider } from '@/components/ui/tooltip';
import type { ExternalAppEntryVm } from '@/types';
import '@/i18n';

const api = vi.hoisted(() => ({ list: vi.fn(), preferences: vi.fn(), open: vi.fn(), openDefault: vi.fn() }));
vi.mock('@/api', () => ({
  openExternalUrl: vi.fn(() => Promise.resolve()),
  listExternalApps: api.list,
  getExternalAppPreferences: api.preferences,
  openWithExternalApp: api.open,
  openFileWithSystemApp: api.openDefault,
}));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const app = (id: string): ExternalAppEntryVm => ({ id, label: id === 'zed' ? 'Zed' : id, iconKey: id, available: true, executable: `/bin/${id}`, launch: 'line-column', builtin: true, hidden: false });

describe('Markdown local file link menu', () => {
  beforeEach(() => {
    externalAppsStore.resetForTests();
    localStorage.clear();
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: vi.fn().mockResolvedValue(undefined) } });
  });
  afterEach(() => { document.body.replaceChildren(); vi.clearAllMocks(); });

  async function renderLink(handler: MarkdownResourceLinkHandler, markdown = '[client.rs:2727](src/client.rs:2727)') {
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    await act(async () => root.render(
      <TooltipProvider>
        <MarkdownResourceLinkProvider handler={handler}>
          <Markdown>{markdown}</Markdown>
        </MarkdownResourceLinkProvider>
      </TooltipProvider>,
    ));
    const link = container.querySelector<HTMLAnchorElement>('a')!;
    const openMenu = async () => {
      await act(async () => { link.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 10 })); });
      await act(async () => { await Promise.resolve(); });
      await act(async () => { await Promise.resolve(); });
    };
    const items = () => Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).map((item) => item.textContent?.trim() ?? '');
    const click = async (label: string) => {
      const item = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).reverse().find((candidate) => candidate.textContent?.trim().startsWith(label));
      expect(item, `menu item ${label}`).toBeInstanceOf(HTMLElement);
      await act(async () => { item!.click(); });
    };
    return { container, root, link, openMenu, items, click };
  }

  it('formats path positions as :line and :line:column', () => {
    expect(pathPositionSuffix(null, null)).toBe('');
    expect(pathPositionSuffix(12, null)).toBe(':12');
    expect(pathPositionSuffix(12, 1)).toBe(':12');
    expect(pathPositionSuffix(12, 5)).toBe(':12:5');
  });

  it('offers 打开 · 打开方式 · 在文件管理器中打开 ── 复制路径 · 复制相对路径（带行号） ── 引用到对话 with the link position', async () => {
    api.list.mockResolvedValue([app('vscode'), app('zed')]);
    api.preferences.mockResolvedValue({ hidden: [], order: [], custom: [] });
    api.open.mockResolvedValue(undefined);
    const handler: MarkdownResourceLinkHandler = {
      openLocalFile: vi.fn(),
      resolveLocalFile: vi.fn(async (rawHref: string) => ({ status: 'resolved', target: { projectId: 'p', workspacePath: null, canonicalPath: 'D:/repo/src/client.rs', relativePath: 'src/client.rs', externalAccessToken: null, line: 2727, column: null } })),
      revealLocalFile: vi.fn(async () => undefined),
      referenceLocalFile: vi.fn(async () => undefined),
    } as MarkdownResourceLinkHandler;
    const { root, openMenu, items, click } = await renderLink(handler);
    try {
      await openMenu();
      expect(handler.resolveLocalFile).toHaveBeenCalledWith('src/client.rs:2727');
      await act(async () => { await externalAppsStore.ensure(); });
      await act(async () => { await Promise.resolve(); });
      expect(items().slice(0, 1)).toEqual(['打开']);
      expect(items()).toContain('在文件管理器中打开');
      expect(items()).toContain('复制绝对路径');
      expect(items()).toContain('复制相对路径（带行号）');
      expect(items()).toContain('引用到对话');
      // The detected editors render as named icon items inside the 打开方式 row.
      const row = document.querySelector('[data-open-with-row="true"]');
      expect(row).not.toBeNull();
      const icons = Array.from(row!.querySelectorAll<HTMLElement>('[data-open-with-app]'));
      expect(icons.map((icon) => icon.getAttribute('aria-label'))).toEqual(['vscode', 'Zed']);

      await click('复制相对路径（带行号）');
      expect(navigator.clipboard.writeText).toHaveBeenLastCalledWith('src/client.rs:2727');
      await openMenu();
      await click('复制绝对路径');
      expect(navigator.clipboard.writeText).toHaveBeenLastCalledWith('D:/repo/src/client.rs');
      await openMenu();
      await act(async () => { document.querySelector<HTMLElement>('[data-open-with-app="zed"]')!.click(); });
      // Zed receives the position through the 打开方式 target.
      expect(api.open).toHaveBeenCalledWith(expect.objectContaining({ appId: 'zed', canonicalPath: 'D:/repo/src/client.rs', line: 2727 }));
      await openMenu();
      await click('在文件管理器中打开');
      expect(handler.revealLocalFile).toHaveBeenCalledWith(expect.objectContaining({ relativePath: 'src/client.rs' }));
      await openMenu();
      await click('引用到对话');
      expect(handler.referenceLocalFile).toHaveBeenCalledTimes(1);
      await openMenu();
      await click('打开');
      expect(handler.openLocalFile).toHaveBeenCalledWith('src/client.rs:2727');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('shows only 打开 when the handler cannot resolve links', async () => {
    const openLocalFile = vi.fn();
    const { root, openMenu, items, click } = await renderLink({ openLocalFile });
    try {
      await openMenu();
      expect(items()).toEqual(['打开']);
      await click('打开');
      expect(openLocalFile).toHaveBeenCalledWith('src/client.rs:2727');
    } finally {
      await act(async () => root.unmount());
    }
  });
});
