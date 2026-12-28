/** @vitest-environment jsdom */
import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { RightWorkspaceResource } from '@/components/workspace/right-workspace-context';
import type { RightWorkspaceFileTargetVm } from '@/types';

const mocks = vi.hoisted(() => ({ resolve: vi.fn(), reveal: vi.fn(), add: vi.fn(), get: vi.fn(), close: vi.fn(), capture: vi.fn(), available: true,
  pin: vi.fn(), closeOthers: vi.fn(), closeRight: vi.fn(), closeAll: vi.fn(), openDefault: vi.fn(), revealInFileManager: vi.fn(), tabs: null as RightWorkspaceResource[] | null }));
vi.mock('@/api', () => ({
  resolveRightWorkspaceFileTarget: mocks.resolve, revealRightWorkspaceFile: mocks.reveal,
  // No editor detected in tests: the "打开方式" row degrades to "用默认应用打开".
  listExternalApps: async () => [], getExternalAppPreferences: async () => ({ hidden: [], order: [], custom: [] }),
  openWithExternalApp: vi.fn(), openFileWithSystemApp: mocks.openDefault, openWorkspacePathInFileManager: mocks.revealInFileManager,
}));
vi.mock('@/components/workspace/right-workspace-context', () => ({ useRightWorkspaceCommands: () => ({
  getResource: mocks.get, closeTab: mocks.close, listTabs: () => mocks.tabs ?? [artifact], setTabPinned: mocks.pin,
  closeOtherTabs: mocks.closeOthers, closeTabsToRight: mocks.closeRight, closeAllTabs: mocks.closeAll,
}) }));
vi.mock('@/components/workspace/workspace-file-reference-bridge', () => ({
  useWorkspaceFileReferenceCommands: () => ({ available: mocks.available, captureFileReferenceTarget: mocks.capture }),
  useWorkspaceFileReferencePresentation: () => ({ isDocked: true }),
}));
import { RightWorkspaceFileMenu } from '@/components/workspace/RightWorkspaceFileMenu';
import { rightWorkspaceFileSource } from '@/lib/file-reference-source';
import '@/i18n';
import { TooltipProvider } from '@/components/ui/tooltip';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const fileBrowserSelectedKey = 'file:p:D:/repo/review.json';
const artifact: RightWorkspaceResource = { kind: 'conversation-asset', key: 'artifact', scopeKey: 'scope',
  assetKind: 'artifact', name: 'review.json', title: 'review', attention: false,
  locator: { projectId: 'p', taskId: 'task', runId: 'run', roundId: 'round', nodeId: 'node', attemptId: 'attempt', branchId: 'root' } };
const source = rightWorkspaceFileSource(artifact)!;
const target: RightWorkspaceFileTargetVm = { source, projectId: 'p', name: 'review.json', absolutePath: 'D:/runtime/artifacts/review.json',
  relativePath: 'artifacts/review.json', relativeBase: 'attempt', workspacePath: null, byteLength: 2, mimeType: 'application/json', availability: { kind: 'available' } };
let root: Root;
let container: HTMLDivElement;
const click = async (label: string) => {
  // Radix keeps a closing menu mounted for its exit animation; the newest menu is the last match.
  const item = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).reverse().find((candidate) => candidate.textContent?.trim().startsWith(label));
  expect(item, `menu item ${label}`).toBeInstanceOf(HTMLElement);
  await act(async () => { item!.click(); });
};
async function render(tab = artifact) {
  const activate = vi.fn();
  await act(async () => { root.render(<TooltipProvider><RightWorkspaceFileMenu tab={tab}><div data-tab="true"><button onClick={activate}>Tab</button></div></RightWorkspaceFileMenu></TooltipProvider>); });
  return activate;
}
async function open() { await act(async () => { container.querySelector('[data-tab]')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2, clientX: 10, clientY: 10 })); }); }

const ACTION_LABELS = ['用默认应用打开', '在文件管理器中打开', '引用到对话', '复制绝对路径', '复制相对路径'];
const CLOSE_LABELS = ['固定', '关闭', '关闭其他', '关闭右侧', '全部关闭'];
const itemByLabel = (label: string) => Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]'))
  .find((candidate) => candidate.textContent?.trim().startsWith(label)) ?? null;

/** Unified menu v1: ① 打开方式 · 在文件管理器中打开 ── ② 引用到对话 · 复制路径 · 复制相对路径 ── 固定 ── 关闭族. */
function fileActions({ withOpenWith = true } = {}) {
  const items = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]:not([data-resource-close])')).filter((item) => !CLOSE_LABELS.some((label) => item.textContent?.trim().startsWith(label)));
  expect(items.map((item) => item.textContent?.trim())).toEqual(withOpenWith ? ACTION_LABELS : ACTION_LABELS.slice(1));
  const close = document.querySelectorAll('[role="menuitem"][data-resource-close]');
  expect(close).toHaveLength(1);
  expect(close[0].hasAttribute('data-disabled')).toBe(false);
  // "关闭" carries the tab title after it; the rest are exact.
  expect(Array.from(document.querySelectorAll('[role="menuitem"]')).map((item) => item.textContent?.trim()).slice(-5)
    .every((label, index) => label.startsWith(CLOSE_LABELS[index]))).toBe(true);
  return items;
}

describe('right workspace file actions', () => {
  beforeEach(() => {
    container = document.body.appendChild(document.createElement('div')); root = createRoot(container);
    vi.clearAllMocks(); mocks.resolve.mockResolvedValue(target); mocks.reveal.mockResolvedValue(undefined); mocks.revealInFileManager.mockResolvedValue(undefined);
    mocks.available = true;
    mocks.get.mockReturnValue(artifact); mocks.add.mockReturnValue({ kind: 'added' }); mocks.capture.mockReturnValue(mocks.add);
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: vi.fn().mockResolvedValue(undefined) } });
  });
  afterEach(() => { act(() => root.unmount()); container.remove(); });

  it('loads only after right click and copies the background tab path without activating it', async () => {
    const activate = await render(); expect(mocks.resolve).not.toHaveBeenCalled();
    const dom = container.querySelector('[data-tab]'); await open();
    expect(mocks.resolve).toHaveBeenCalledExactlyOnceWith(source);
    fileActions();
    await render(); expect(container.querySelector('[data-tab]')).toBe(dom);
    expect(document.querySelector('[data-right-workspace-file-menu]')).not.toBeNull();
    await click('复制相对路径');
    expect(navigator.clipboard.writeText).toHaveBeenCalledWith('artifacts/review.json');
    expect(activate).not.toHaveBeenCalled();
  });

  it('revalidates and adds structured current-file context rather than a Diff quote', async () => {
    await render(); await open(); await click('引用到对话');
    expect(mocks.resolve).toHaveBeenCalledTimes(2);
    expect(mocks.add).toHaveBeenCalledWith(expect.objectContaining({ source, name: 'review.json' }), { isDocked: true });
  });

  it('keeps composer focus when validation finishes before menu close autofocus', async () => {
    const input = document.body.appendChild(document.createElement('textarea'));
    mocks.add.mockImplementationOnce(() => { input.focus(); return { kind: 'added' }; });
    try {
      await render(); await open(); await click('引用到对话');
      expect(document.activeElement).toBe(input);
    } finally { input.remove(); }
  });

  it('reveals the exact controlled source', async () => {
    await render(); await open(); await click('在文件管理器中打开');
    expect(mocks.reveal).toHaveBeenCalledExactlyOnceWith(source);
  });

  it('keeps record paths copyable when the file is unavailable', async () => {
    mocks.resolve.mockResolvedValue({ ...target, availability: { kind: 'unavailable', code: 'conversation.workspace-file-not-found', params: {} } });
    await render(); await open();
    // Unavailable files keep both copy actions; reveal and reference are disabled and no app row is offered.
    expect(itemByLabel('复制绝对路径')?.hasAttribute('data-disabled')).toBe(false);
    expect(itemByLabel('复制相对路径')?.hasAttribute('data-disabled')).toBe(false);
    expect(itemByLabel('在文件管理器中打开')?.hasAttribute('data-disabled')).toBe(true);
    expect(itemByLabel('引用到对话')?.hasAttribute('data-disabled')).toBe(true);
    expect(itemByLabel('用默认应用打开')).toBeNull();
  });

  it('disables reference without a receiving composer while retaining copy and reveal', async () => {
    mocks.available = false;
    await render(); await open();
    expect(itemByLabel('在文件管理器中打开')?.hasAttribute('data-disabled')).toBe(false);
    expect(itemByLabel('引用到对话')?.hasAttribute('data-disabled')).toBe(true);
  });

  it('shows a metadata error with all file operations disabled', async () => {
    mocks.resolve.mockRejectedValue({ code: 'conversation.workspace-file-not-found', params: {} });
    await render(); await open();
    expect(document.querySelector('[role="status"]')?.textContent).toBeTruthy();
    for (const item of fileActions({ withOpenWith: false })) expect(item.hasAttribute('data-disabled')).toBe(true);
    await act(async () => document.querySelector<HTMLElement>('[data-resource-close]')!.click());
    expect(mocks.close).toHaveBeenCalledExactlyOnceWith(artifact.key);
  });

  it('closes the background resource without waiting for file metadata', async () => {
    mocks.resolve.mockReturnValueOnce(new Promise(() => {}));
    const activate = await render(); await open();
    await act(async () => document.querySelector<HTMLElement>('[data-resource-close]')!.click());
    expect(mocks.close).toHaveBeenCalledExactlyOnceWith(artifact.key);
    expect(activate).not.toHaveBeenCalled();
  });

  it('reports an opener failure in a floating alert after the menu closes', async () => {
    mocks.reveal.mockRejectedValue({ code: 'workspace-file.file-manager-open-failed', params: {} });
    await render(); await open(); await click('在文件管理器中打开');
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect(document.querySelector('[role="alert"]')?.textContent).toBeTruthy();
  });

  it('discards late metadata after closing and reopening the menu', async () => {
    let finish!: (target: RightWorkspaceFileTargetVm) => void;
    mocks.resolve.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    await render(); await open();
    expect(document.querySelector('[role="status"]')?.textContent).toBeTruthy();
    await act(async () => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    await open();
    await act(async () => finish({ ...target, absolutePath: 'D:/wrong-file' }));
    await click('复制绝对路径');
    expect(navigator.clipboard.writeText).toHaveBeenCalledWith(target.absolutePath);
  });

  it('does not add a file if the tab changes source during reference validation', async () => {
    await render(); await open();
    let finish!: (target: RightWorkspaceFileTargetVm) => void;
    mocks.resolve.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    await click('引用到对话'); mocks.get.mockReturnValue(null);
    await act(async () => finish(target));
    expect(mocks.add).not.toHaveBeenCalled();
  });

  it('discards validation when a Git review keeps its tab key but switches file', async () => {
    const git = { kind: 'file-diff' as const, key: 'review', scopeKey: 'scope', title: 'git', attention: false,
      projectId: 'p', gitSource: { kind: 'workspace' as const, workspacePath: 'D:/worktree', path: 'src/a.ts', area: 'unstaged' as const } };
    mocks.get.mockReturnValue(git);
    await render(git); await open();
    let finish!: (target: RightWorkspaceFileTargetVm) => void;
    mocks.resolve.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    await click('引用到对话');
    mocks.get.mockReturnValue({ ...git, gitSource: { ...git.gitSource, path: 'src/b.ts' } });
    await act(async () => finish(target));
    expect(mocks.add).not.toHaveBeenCalled();
  });

  it('shows the unified file actions for a workflow-generated attachment tab and routes pin/close-family through commands', async () => {
    const locator = artifact.locator;
    const attachment = {
      kind: 'turn-attachment' as const,
      key: 'turn-attachment:set-1:attachment-1',
      scopeKey: 'scope',
      title: 'report.md',
      description: 'report.md',
      attention: false,
      locator,
      changeSetId: 'set-1',
      attachmentId: 'attachment-1',
    };
    const attachmentSource = {
      kind: 'turn-attachment' as const,
      locator,
      changeSetId: 'set-1',
      attachmentId: 'attachment-1',
    };
    mocks.get.mockReturnValue(attachment);
    mocks.resolve.mockResolvedValue({ ...target, source: attachmentSource, name: 'report.md',
      absolutePath: 'D:/runtime/attempt/attachments/report.md', relativePath: 'attachments/report.md' });

    expect(rightWorkspaceFileSource(attachment)).toEqual(attachmentSource);
    // A second tab to the right keeps "关闭其他 / 关闭右侧" enabled.
    mocks.tabs = [attachment, { kind: 'terminal', key: 'terminal', scopeKey: 'scope', title: 'Terminal', attention: false }];
    await render(attachment);
    await open();
    expect(mocks.resolve).toHaveBeenCalledExactlyOnceWith(attachmentSource);
    fileActions();
    await click('固定');
    expect(mocks.pin).toHaveBeenCalledWith(attachment.key, true);
    await open();
    await click('关闭其他');
    expect(mocks.closeOthers).toHaveBeenCalledWith(attachment.key);
    await open();
    await click('全部关闭');
    expect(mocks.closeAll).toHaveBeenCalled();
    await open();
    await click('用默认应用打开');
    expect(mocks.openDefault).toHaveBeenCalledWith(expect.objectContaining({ canonicalPath: 'D:/runtime/attempt/attachments/report.md' }));
    mocks.tabs = null;
  });

  it('targets the selected file of the project file-browser tab with 打开方式, reveal, copy, pin and the close family', async () => {
    const selectedFile = { kind: 'file' as const, key: fileBrowserSelectedKey, scopeKey: 'scope', projectId: 'p', workspacePath: null, title: 'review.json', attention: false,
      locator: { projectId: 'p', canonicalPath: 'D:/repo/review.json', relativePath: 'review.json', scope: 'workspace' as const }, target: null, targetRevision: 0 };
    const browser: RightWorkspaceResource = { kind: 'file-browser', key: 'file-browser:p', scopeKey: 'scope', projectId: 'p', title: '工作空间', attention: false,
      root: { kind: 'available', workspacePath: null }, browseMain: false, selectedFile };
    mocks.get.mockReturnValue(browser);
    mocks.tabs = [browser, { kind: 'terminal', key: 'terminal', scopeKey: 'scope', title: 'Terminal', attention: false }];
    await render(browser); expect(mocks.resolve).not.toHaveBeenCalled();
    await open();
    // No metadata round trip: the selected file is already known, so the menu is immediate.
    expect(mocks.resolve).not.toHaveBeenCalled();
    expect(Array.from(document.querySelectorAll('[role="menuitem"]')).map((item) => item.textContent?.trim())).toEqual([
      '用默认应用打开', '在文件管理器中打开', '复制绝对路径', '复制相对路径', '固定', '关闭', '关闭其他', '关闭右侧', '全部关闭',
    ]);
    await click('用默认应用打开');
    expect(mocks.openDefault).toHaveBeenCalledWith({ projectId: 'p', workspacePath: null, canonicalPath: 'D:/repo/review.json', externalAccessToken: null });
    await open();
    await click('在文件管理器中打开');
    expect(mocks.revealInFileManager).toHaveBeenCalledWith({ projectId: 'p', workspacePath: null }, 'review.json');
    await open();
    await click('复制相对路径');
    expect(navigator.clipboard.writeText).toHaveBeenLastCalledWith('review.json');
    await open();
    await click('固定');
    expect(mocks.pin).toHaveBeenCalledWith(browser.key, true);
    await open();
    await click('关闭右侧');
    expect(mocks.closeRight).toHaveBeenCalledWith(browser.key);
    mocks.tabs = null;
  });

  it('maps both conversation changes and Git comparisons to their own current-file source', () => {
    const locator = artifact.locator;
    expect(rightWorkspaceFileSource({ kind: 'file-version', key: 'v', scopeKey: 'scope', title: 'version', attention: false,
      locator, changeSetId: 'set', changeId: 'change' })).toEqual({ kind: 'turn-file', locator, changeSetId: 'set', changeId: 'change' });
    expect(rightWorkspaceFileSource({ kind: 'file-diff', key: 'g', scopeKey: 'scope', title: 'git', attention: false,
      projectId: 'p', gitSource: { kind: 'workspace', workspacePath: 'D:/worktree', path: 'src/a.ts', area: 'unstaged' } }))
      .toEqual({ kind: 'git-file', projectId: 'p', workspacePath: 'D:/worktree', relativePath: 'src/a.ts' });
  });
});
