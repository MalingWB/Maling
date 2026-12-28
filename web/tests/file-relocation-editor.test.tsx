/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import type { FileWorkspaceResource } from '@/components/workspace/right-workspace-context';
import type { WorkspaceDirectoryEntryVm } from '@/types';
import { saveMarkdownViewPreference } from '@/lib/markdown-view-preference';

vi.mock('@/api', async (original) => ({
  ...await original<typeof import('@/api')>(), readFileResource: vi.fn(), writeFileResource: vi.fn(),
  moveWorkspaceEntry: vi.fn(), listWorkspaceDirectory: vi.fn().mockResolvedValue([]),
}));
vi.mock('@/components/workspace/right-workspace-context', async (original) => ({
  ...await original<typeof import('@/components/workspace/right-workspace-context')>(),
  useRightWorkspaceCommands: () => ({ scopeKey: 'draft:p', openResource: vi.fn() }),
}));

import { moveWorkspaceEntry, readFileResource, writeFileResource } from '@/api';
import { FileContent } from '@/components/workspace/files/FileWorkspacePanel';
import { fileContentStore } from '@/components/workspace/files/file-content-store';
import { FileExplorerStore } from '@/components/workspace/files/file-explorer-store';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

it.each(['source', 'rich'] as const)('withdraws the real %s editor during relocation and unlocks the old path on failure', async (mode) => {
  const project = { projectId: 'p', workspacePath: null };
  const file: FileWorkspaceResource = { ...project, kind: 'file', key: 'file:p:doc', scopeKey: 'draft:p', title: 'notes.md',
    attention: false, target: null, targetRevision: 0,
    locator: { projectId: 'p', canonicalPath: 'D:/repo/src/notes.md', relativePath: 'src/notes.md', scope: 'workspace' } };
  const dir: WorkspaceDirectoryEntryVm = { name: 'src', relativePath: 'src', canonicalPath: 'D:/repo/src',
    kind: 'directory', hasChildren: true, modifiedAtNs: null, byteLength: null };
  const revision = { modifiedAtNs: '1', byteLength: 7, contentHash: 'before' };
  vi.mocked(readFileResource).mockResolvedValue({ kind: 'text', content: '# Notes', locator: file.locator, name: file.title,
    revision, externalAccessGrant: null, editable: true, language: 'markdown', encoding: 'utf-8', lineEnding: 'lf', limitationCode: null });
  vi.mocked(writeFileResource).mockResolvedValue(revision);
  let rejectMove!: () => void;
  vi.mocked(moveWorkspaceEntry).mockImplementationOnce(() => new Promise((_resolve, reject) => {
    rejectMove = () => reject({ code: 'workspace-file.already-exists' });
  }));
  saveMarkdownViewPreference(file.title, mode);
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
  const store = new FileExplorerStore();
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const writable = mode === 'rich' ? '.gb-rich-markdown[contenteditable="true"]' : '.cm-content[contenteditable="true"]';
  const waitForSurface = async () => {
    const deadline = Date.now() + 8_000;
    while (!host.querySelector(writable) && Date.now() < deadline) {
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 25)); });
    }
    expect(host.querySelector(writable)).not.toBeNull();
  };
  try {
    await act(async () => root.render(<TooltipProvider><FileContent resource={file} /></TooltipProvider>));
    await waitForSurface();
    store.cutEntry(project, dir);
    let result!: ReturnType<typeof store.pasteEntry>;
    await act(async () => { result = store.pasteEntry(project, 'dest'); });
    expect(rejectMove).toBeTypeOf('function');
    expect.soft(host.querySelector('[contenteditable="true"]')).toBeNull();
    expect.soft(host.querySelector('.cm-content[contenteditable="false"]')?.textContent).toContain('Notes');
    await act(async () => {
      rejectMove();
      expect(await result).toMatchObject({ status: 'failed', errorCode: 'workspace-file.already-exists' });
    });
    await waitForSurface();
    await act(async () => {
      fileContentStore.updateText(file.key, 'editable again');
      expect(await fileContentStore.flush(file.key)).toBe(true);
    });
    expect(writeFileResource).toHaveBeenLastCalledWith(expect.objectContaining({ canonicalPath: file.locator.canonicalPath, content: 'editable again' }));
  } finally {
    await act(async () => root.unmount());
    host.remove();
    await fileContentStore.release(file.key);
    window.localStorage.clear();
    vi.clearAllMocks();
  }
}, 30_000);
