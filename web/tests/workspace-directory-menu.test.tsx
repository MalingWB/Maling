/** @vitest-environment jsdom */
import { act } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createRoot } from 'react-dom/client';
import { ContextMenu, ContextMenuContent, ContextMenuTrigger } from '@/components/ui/context-menu';
import { TooltipProvider } from '@/components/ui/tooltip';
import { WorkspaceDirectoryContextMenu, WorkspaceRootPasteItems } from '@/components/workspace/files/WorkspaceDirectoryContextMenu';
import type { WorkspaceDirectoryEntryVm } from '@/types';
import '@/i18n';

vi.mock('@/api', () => ({
  listExternalApps: async () => [],
  getExternalAppPreferences: async () => ({ hidden: [], order: [], custom: [] }),
  openWithExternalApp: vi.fn(),
  openFileWithSystemApp: vi.fn(),
  openWorkspacePathInFileManager: vi.fn(),
}));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const openWith = { target: { projectId: 'p', workspacePath: null, canonicalPath: 'D:\repo\src', externalAccessToken: null }, onError: () => undefined };

const folder: WorkspaceDirectoryEntryVm = {
  name: 'src', relativePath: 'src', canonicalPath: 'D:\\repo\\src', kind: 'directory', hasChildren: true, byteLength: null, modifiedAtNs: '1',
};
const file: WorkspaceDirectoryEntryVm = {
  name: 'a.ts', relativePath: 'src/a.ts', canonicalPath: 'D:\\repo\\src\\a.ts', kind: 'file', hasChildren: false, byteLength: 12, modifiedAtNs: '1',
};

async function openMenu(element: React.ReactElement) {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  await act(async () => root.render(
    <TooltipProvider>
      <ContextMenu>
        <ContextMenuTrigger asChild><button data-tab="true">Row</button></ContextMenuTrigger>
        <ContextMenuContent>{element}</ContextMenuContent>
      </ContextMenu>
    </TooltipProvider>,
  ));
  await act(async () => { host.querySelector('[data-tab]')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 10 })); });
  await act(async () => { await Promise.resolve(); });
  const reopen = async () => {
    // Selecting an item closes the menu; each assertion starts from a fresh open.
    await act(async () => { host.querySelector('[data-tab]')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 10 })); });
    await act(async () => { await Promise.resolve(); });
  };
  const items = () => Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).map((item) => `${item.textContent?.trim()}${item.hasAttribute('data-disabled') ? ' [disabled]' : ''}`);
  const click = async (label: string) => {
    const item = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find((candidate) => candidate.textContent?.trim() === label);
    expect(item, `menu item ${label}`).toBeInstanceOf(HTMLElement);
    await act(async () => { item!.click(); });
  };
  return { root, items, click, reopen };
}

describe('directory context menu v1', () => {
  afterEach(() => document.body.replaceChildren());

  it('offers a folder: 在文件管理器中打开 · 在此目录打开终端 · 在此文件夹中搜索 ── 新建 ── 剪切 · 复制 · 粘贴 · 重命名 ── 删除', async () => {
    const onCut = vi.fn(); const onCopy = vi.fn(); const onPaste = vi.fn();
    const onOpenTerminal = vi.fn(); const onSearchInFolder = vi.fn();
    const entryActions = { onCreate: vi.fn(), onRename: vi.fn(), onDelete: vi.fn() };
    const { root, items, click, reopen } = await openMenu(
      <WorkspaceDirectoryContextMenu canonicalPath={folder.canonicalPath} relativePath={folder.relativePath} entry={folder}
        onCopyFailed={() => undefined} onOpenInFileManager={() => undefined}
        clipboard={{ mode: 'cut', canPaste: true, onCut, onCopy, onPaste }}
        onOpenTerminal={onOpenTerminal} onSearchInFolder={onSearchInFolder} openWith={openWith} entryActions={entryActions} />,
    );
    try {
      // 10 visible items in 4 groups; folders carry neither copy-path items nor 打开方式 (which opens files).
      expect(items()).toEqual(['在文件管理器中打开', '在此目录打开终端', '在此文件夹中搜索', '新建文件', '新建文件夹', '剪切', '复制', '粘贴', '重命名', '删除']);
      await click('在此目录打开终端');
      expect(onOpenTerminal).toHaveBeenCalledWith('src');
      await reopen();
      await click('在此文件夹中搜索');
      expect(onSearchInFolder).toHaveBeenCalledWith('src');
      await reopen();
      await click('剪切');
      expect(onCut).toHaveBeenCalledWith(folder);
      await reopen();
      await click('粘贴');
      expect(onPaste).toHaveBeenCalledWith('src');
      await reopen();
      await click('新建文件夹');
      expect(entryActions.onCreate).toHaveBeenCalledWith(folder, 'directory');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('offers a file: 打开方式 · 在文件管理器中打开 ── 复制路径 · 复制相对路径 ── 剪切 · 复制 (no 新建, paste, terminal or search)', async () => {
    const { root, items, click } = await openMenu(
      <WorkspaceDirectoryContextMenu canonicalPath={file.canonicalPath} relativePath={file.relativePath} entry={file}
        onCopyFailed={() => undefined} onOpenInFileManager={() => undefined}
        clipboard={{ mode: 'copy', canPaste: false, onCut: () => undefined, onCopy: () => undefined, onPaste: () => undefined }}
        onOpenTerminal={() => undefined} onSearchInFolder={() => undefined} openWith={openWith} />,
    );
    try {
      expect(items()).toEqual(['用默认应用打开', '在文件管理器中打开', '复制绝对路径', '复制相对路径', '剪切', '复制']);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('renders a disabled paste for the root when the clipboard cannot be pasted', async () => {
    const onPaste = vi.fn();
    const { root, items, click } = await openMenu(<WorkspaceRootPasteItems canPaste={false} onPaste={onPaste} />);
    try {
      expect(items()).toEqual(['粘贴 [disabled]']);
      await click('粘贴');
      expect(onPaste).not.toHaveBeenCalled();
    } finally {
      await act(async () => root.unmount());
    }
  });
});
