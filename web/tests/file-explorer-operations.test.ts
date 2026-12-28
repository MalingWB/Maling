import { beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  listWorkspaceDirectory: vi.fn(),
  searchWorkspaceFiles: vi.fn(),
  createWorkspaceEntry: vi.fn(),
  renameWorkspaceEntry: vi.fn(),
  deleteWorkspaceEntry: vi.fn(),
  restoreWorkspaceEntry: vi.fn(),
  moveWorkspaceEntry: vi.fn(),
  copyWorkspaceEntry: vi.fn(),
  readFileResource: vi.fn(),
  resolveMarkdownImage: vi.fn(),
  writeFileResource: vi.fn(),
  releaseExternalFileAccess: vi.fn().mockResolvedValue(undefined),
  releaseWorkspaceFilePreview: vi.fn().mockResolvedValue(undefined),
  renewExternalFileAccess: vi.fn(),
  startWorkspaceFileWatch: vi.fn().mockResolvedValue(undefined),
  stopWorkspaceFileWatch: vi.fn().mockResolvedValue(undefined),
  subscribeWorkspaceFileChanges: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock('@/api', () => api);

import {
  FILE_TREE_DRAFT_ID,
  FileExplorerStore,
  fileTreeView,
  fileTreeWithDraft,
  type FileTreeEntryMutation,
} from '@/components/workspace/files/file-explorer-store';
import { fileContentStore } from '@/components/workspace/files/file-content-store';
import type { FileWorkspaceResource } from '@/components/workspace/right-workspace-context';
import { FALLBACK_WORKSPACE_FILES } from '@/components/workspace/workspace-layout';
import type { WorkspaceDirectoryEntryVm } from '@/types';

const PROJECT = { projectId: 'project-1', workspacePath: null };

const entry = (relativePath: string, kind: 'file' | 'directory'): WorkspaceDirectoryEntryVm => ({
  name: relativePath.slice(relativePath.lastIndexOf('/') + 1),
  relativePath,
  canonicalPath: `D:\\repo\\${relativePath.replaceAll('/', '\\')}`,
  kind,
  hasChildren: kind === 'directory',
  byteLength: kind === 'file' ? 0 : null,
  modifiedAtNs: '1',
});

function textResource(relativePath: string, projectId = PROJECT.projectId): FileWorkspaceResource {
  const file = entry(relativePath, 'file');
  return { kind: 'file', key: `file:${projectId}:${file.canonicalPath}`, projectId, workspacePath: null,
    scopeKey: 'test', title: file.name, attention: false, target: null, targetRevision: 0,
    locator: { projectId, canonicalPath: file.canonicalPath, relativePath, scope: 'workspace' } };
}

const textSnapshot = (file: FileWorkspaceResource, content: string) => ({ kind: 'text' as const, name: file.title,
  locator: file.locator, content, editable: true, externalAccessGrant: null, encoding: 'utf-8', lineEnding: 'lf', language: 'text', limitationCode: null,
  revision: { byteLength: content.length, contentHash: content, modifiedAtNs: '1' } });

let listing: Record<string, WorkspaceDirectoryEntryVm[]>;

function createStore() {
  const store = new FileExplorerStore();
  store.configure(FALLBACK_WORKSPACE_FILES);
  return store;
}

async function readyStore() {
  const store = createStore();
  await store.loadRoot(PROJECT);
  return store;
}

function recordMutations(store: FileExplorerStore) {
  const mutations: FileTreeEntryMutation[] = [];
  store.subscribeEntryMutations((mutation) => mutations.push(mutation));
  return mutations;
}

beforeEach(() => {
  vi.clearAllMocks();
  listing = {
    '': [entry('src', 'directory'), entry('README.md', 'file')],
    src: [entry('src/lib', 'directory'), entry('src/main.rs', 'file')],
    'src/lib': [entry('src/lib/mod.rs', 'file')],
  };
  api.listWorkspaceDirectory.mockImplementation(async (_projectId: string, path: string) => listing[path] ?? []);
});

describe('file tree draft rows', () => {
  it('places a file draft after folders and a folder draft first', async () => {
    const store = await readyStore();
    const roots = store.snapshot(PROJECT).roots;

    expect(fileTreeWithDraft(roots, { parentRelativePath: '', kind: 'file' }).map((node) => node.id))
      .toEqual(['src', FILE_TREE_DRAFT_ID, 'README.md']);
    expect(fileTreeWithDraft(roots, { parentRelativePath: '', kind: 'directory' }).map((node) => node.id))
      .toEqual([FILE_TREE_DRAFT_ID, 'src', 'README.md']);
  });

  it('expands and loads the parent folder before showing the draft inside it', async () => {
    const store = await readyStore();

    await store.startDraft(PROJECT, 'src', 'file');

    const snapshot = store.snapshot(PROJECT);
    expect(snapshot.expanded.has('src')).toBe(true);
    expect(snapshot.draft).toEqual({ parentRelativePath: 'src', kind: 'file' });
    const src = fileTreeWithDraft(snapshot.roots, snapshot.draft).find((node) => node.id === 'src');
    expect(src?.children?.map((node) => node.id)).toEqual(['src/lib', FILE_TREE_DRAFT_ID, 'src/main.rs']);
  });

  it('never folds a draft folder into a compact folder chain', async () => {
    listing.empty = [];
    listing[''] = [entry('empty', 'directory')];
    const store = await readyStore();
    await store.startDraft(PROJECT, 'empty', 'directory');

    const snapshot = store.snapshot(PROJECT);
    const view = fileTreeView(fileTreeWithDraft(snapshot.roots, snapshot.draft), 'compact');

    expect(view[0]?.displayName).toBe('empty');
    expect(view[0]?.children?.map((node) => node.id)).toEqual([FILE_TREE_DRAFT_ID]);
  });
});

describe('file tree operations and undo', () => {
  it('creates an entry from the draft, then undo moves it to the trash', async () => {
    const store = await readyStore();
    const mutations = recordMutations(store);
    const created = entry('src/new.ts', 'file');
    api.createWorkspaceEntry.mockResolvedValue(created);
    api.deleteWorkspaceEntry.mockResolvedValue({ receiptId: 'r-1', entry: created });

    await store.startDraft(PROJECT, 'src', 'file');
    const result = await store.createEntry(PROJECT, 'new.ts');

    expect(result).toEqual({ status: 'done', entry: created });
    expect(api.createWorkspaceEntry).toHaveBeenCalledWith({
      ...PROJECT,
      parentRelativePath: 'src',
      name: 'new.ts',
      kind: 'file',
    });
    expect(store.snapshot(PROJECT).draft).toBeNull();
    expect(store.snapshot(PROJECT).pendingPath).toBeNull();
    expect(api.listWorkspaceDirectory).toHaveBeenLastCalledWith(PROJECT, 'src');

    expect(await store.undo(PROJECT)).toEqual({ status: 'done', entry: null });
    expect(api.deleteWorkspaceEntry).toHaveBeenCalledWith(PROJECT, 'src/new.ts');
    expect(mutations).toEqual([{ root: PROJECT, kind: 'removed', entry: created }]);
    expect(store.canUndo(PROJECT)).toBe(false);
  });

  it('renames a folder, carries its expanded descendants, and undo restores the original name', async () => {
    const store = await readyStore();
    await store.toggleDirectory(PROJECT, 'src', true);
    await store.toggleDirectory(PROJECT, 'src/lib', true);
    const mutations = recordMutations(store);
    const from = store.snapshot(PROJECT).roots[0]!;
    const to = entry('source', 'directory');
    api.renameWorkspaceEntry.mockResolvedValueOnce(to).mockResolvedValueOnce(entry('src', 'directory'));

    await store.renameEntry(PROJECT, from, 'source');

    expect(api.renameWorkspaceEntry).toHaveBeenCalledWith(PROJECT, 'src', 'source');
    expect(store.snapshot(PROJECT).expanded).toEqual(new Set(['source', 'source/lib']));
    expect(mutations[0]).toMatchObject({ kind: 'moved', from: { relativePath: 'src' }, to });

    await store.undo(PROJECT);

    expect(api.renameWorkspaceEntry).toHaveBeenLastCalledWith(PROJECT, 'source', 'src');
    expect(store.snapshot(PROJECT).expanded).toEqual(new Set(['src', 'src/lib']));
  });

  it('skips a rename that keeps the same name', async () => {
    const store = await readyStore();
    const readme = store.snapshot(PROJECT).roots[1]!;

    expect(await store.renameEntry(PROJECT, readme, 'README.md')).toEqual({ status: 'skipped' });
    expect(api.renameWorkspaceEntry).not.toHaveBeenCalled();
    expect(store.canUndo(PROJECT)).toBe(false);
  });

  it('preserves an undo blocked by a detached editor so it can be retried', async () => {
    const store = await readyStore();
    const [from] = store.snapshot(PROJECT).roots;
    const to = entry('source', 'directory');
    api.renameWorkspaceEntry.mockResolvedValueOnce(to)
      .mockRejectedValueOnce({ code: 'workspace-file.open-in-detached-window', params: {} })
      .mockResolvedValueOnce(from);
    await store.renameEntry(PROJECT, from!, 'source');

    expect(await store.undo(PROJECT)).toMatchObject({
      status: 'failed', errorCode: 'workspace-file.open-in-detached-window',
    });
    expect(store.snapshot(PROJECT).pendingPath).toBeNull();
    expect(store.canUndo(PROJECT)).toBe(true);
    expect(await store.undo(PROJECT)).toEqual({ status: 'done', entry: from });
    expect(store.canUndo(PROJECT)).toBe(false);
  });

  it('deletes to the trash, forgets expanded descendants, and undo restores by receipt', async () => {
    const store = await readyStore();
    await store.toggleDirectory(PROJECT, 'src', true);
    const mutations = recordMutations(store);
    const src = store.snapshot(PROJECT).roots[0]!;
    api.deleteWorkspaceEntry.mockResolvedValue({ receiptId: 'receipt-7', entry: entry('src', 'directory') });
    api.restoreWorkspaceEntry.mockResolvedValue(entry('src', 'directory'));

    await store.deleteEntry(PROJECT, src);

    expect(store.snapshot(PROJECT).expanded.size).toBe(0);
    expect(mutations).toEqual([{ root: PROJECT, kind: 'removed', entry: entry('src', 'directory') }]);
    await store.undo(PROJECT);
    expect(api.restoreWorkspaceEntry).toHaveBeenCalledWith(PROJECT, 'receipt-7');
  });

  it('returns the structured backend error and records nothing when an operation fails', async () => {
    const store = await readyStore();
    api.createWorkspaceEntry.mockRejectedValue({ code: 'workspace-file.already-exists', params: { path: 'D:\\repo\\README.md' } });

    await store.startDraft(PROJECT, '', 'file');
    const result = await store.createEntry(PROJECT, 'README.md');

    expect(result).toEqual({
      status: 'failed',
      errorCode: 'workspace-file.already-exists',
      params: { path: 'D:\\repo\\README.md' },
    });
    expect(store.snapshot(PROJECT).draft).toBeNull();
    expect(store.canUndo(PROJECT)).toBe(false);
  });

  it('drops an undo step whose inverse fails instead of retrying it forever', async () => {
    const store = await readyStore();
    const src = store.snapshot(PROJECT).roots[0]!;
    api.deleteWorkspaceEntry.mockResolvedValue({ receiptId: 'gone', entry: src });
    api.restoreWorkspaceEntry.mockRejectedValue({ code: 'workspace-file.restore-unavailable', params: { reason: 'not-in-trash' } });
    await store.deleteEntry(PROJECT, src);

    const result = await store.undo(PROJECT);

    expect(result).toMatchObject({ status: 'failed', errorCode: 'workspace-file.restore-unavailable' });
    expect(store.canUndo(PROJECT)).toBe(false);
    expect(await store.undo(PROJECT)).toEqual({ status: 'skipped' });
  });

  it('rejects a second write while one is pending and exposes the pending entry', async () => {
    const store = await readyStore();
    const [src, readme] = store.snapshot(PROJECT).roots;
    let finishRename!: (value: WorkspaceDirectoryEntryVm) => void;
    api.renameWorkspaceEntry.mockImplementation(() => new Promise((resolve) => { finishRename = resolve; }));

    const first = store.renameEntry(PROJECT, readme!, 'NOTES.md');
    await vi.waitFor(() => expect(api.renameWorkspaceEntry).toHaveBeenCalled());
    expect(store.snapshot(PROJECT).pendingPath).toBe('README.md');
    expect(await store.deleteEntry(PROJECT, src!)).toEqual({ status: 'skipped' });
    expect(await store.undo(PROJECT)).toEqual({ status: 'skipped' });

    finishRename(entry('NOTES.md', 'file'));
    await first;
    expect(api.deleteWorkspaceEntry).not.toHaveBeenCalled();
    expect(store.snapshot(PROJECT).pendingPath).toBeNull();
  });

  it('keeps only the most recent 20 operations for undo', async () => {
    const store = await readyStore();
    api.createWorkspaceEntry.mockImplementation(async ({ name }: { name: string }) => entry(name, 'file'));
    for (let index = 0; index < 21; index += 1) {
      await store.startDraft(PROJECT, '', 'file');
      await store.createEntry(PROJECT, `file-${index}.txt`);
    }
    api.deleteWorkspaceEntry.mockImplementation(async (_projectId: string, path: string) => ({ receiptId: path, entry: entry(path, 'file') }));

    let undone = 0;
    while (store.canUndo(PROJECT)) {
      await store.undo(PROJECT);
      undone += 1;
    }

    expect(undone).toBe(20);
    expect(api.deleteWorkspaceEntry).not.toHaveBeenCalledWith(PROJECT, 'file-0.txt');
  });
});

describe('cut / copy / paste within the workspace', () => {
  const setup = async () => {
    const store = await readyStore();
    const mutations = recordMutations(store);
    return { store, mutations };
  };

  beforeEach(() => {
    api.moveWorkspaceEntry.mockReset();
    api.renameWorkspaceEntry.mockReset();
    api.copyWorkspaceEntry.mockReset();
  });

  it('cut → paste moves across directories, follows the open file and undoes by moving back', async () => {
    const { store, mutations } = await setup();
    const source = entry('src/a.ts', 'file');
    api.moveWorkspaceEntry
      .mockResolvedValueOnce(entry('lib/a.ts', 'file'))
      .mockResolvedValueOnce(entry('src/a.ts', 'file'));
    store.cutEntry(PROJECT, source);
    expect(store.snapshot(PROJECT).clipboard).toEqual({ mode: 'cut', entry: source });
    // A cut cannot be pasted into its own parent, into itself or into a descendant.
    expect(store.canPaste(PROJECT, 'src')).toBe(false);
    expect(store.canPaste(PROJECT, 'lib')).toBe(true);
    const result = await store.pasteEntry(PROJECT, 'lib');
    expect(result).toEqual({ status: 'done', entry: entry('lib/a.ts', 'file') });
    expect(api.moveWorkspaceEntry).toHaveBeenCalledWith(PROJECT, 'src/a.ts', 'lib');
    expect(store.snapshot(PROJECT).clipboard).toBeNull();
    expect(mutations).toEqual([{ root: PROJECT, kind: 'moved', from: source, to: entry('lib/a.ts', 'file') }]);
    expect(store.canUndo(PROJECT)).toBe(true);
    const undone = await store.undo(PROJECT);
    expect(undone.status).toBe('done');
    expect(api.moveWorkspaceEntry).toHaveBeenLastCalledWith(PROJECT, 'lib/a.ts', 'src');
    expect(mutations.at(-1)).toEqual({ root: PROJECT, kind: 'moved', from: entry('lib/a.ts', 'file'), to: entry('src/a.ts', 'file') });
  });

  it('copy → paste copies with a backend-chosen name, keeps the clipboard and undoes by trashing the copy', async () => {
    const { store, mutations } = await setup();
    api.copyWorkspaceEntry.mockResolvedValueOnce(entry('lib/a (2).ts', 'file'));
    api.deleteWorkspaceEntry.mockResolvedValueOnce({ receiptId: 'receipt-1', entry: entry('lib/a (2).ts', 'file') });
    store.copyEntry(PROJECT, entry('src/a.ts', 'file'));
    expect(store.canPaste(PROJECT, 'src')).toBe(true);
    const result = await store.pasteEntry(PROJECT, 'src');
    expect(result).toEqual({ status: 'done', entry: entry('lib/a (2).ts', 'file') });
    expect(api.copyWorkspaceEntry).toHaveBeenCalledWith(PROJECT, 'src/a.ts', 'src');
    expect(store.snapshot(PROJECT).clipboard).toEqual({ mode: 'copy', entry: entry('src/a.ts', 'file') });
    expect(mutations).toEqual([]);
    const undone = await store.undo(PROJECT);
    expect(undone.status).toBe('done');
    expect(api.deleteWorkspaceEntry).toHaveBeenCalledWith(PROJECT, 'lib/a (2).ts');
  });

  it('skips a paste into an invalid target and surfaces backend conflicts without clearing the clipboard', async () => {
    const { store } = await setup();
    store.cutEntry(PROJECT, entry('docs', 'directory'));
    expect(await store.pasteEntry(PROJECT, 'docs/guide')).toEqual({ status: 'skipped' });
    expect(api.moveWorkspaceEntry).not.toHaveBeenCalled();
    api.moveWorkspaceEntry.mockRejectedValueOnce({ code: 'workspace-file.already-exists', params: { path: 'x' } });
    const failed = await store.pasteEntry(PROJECT, 'lib');
    expect(failed).toEqual({ status: 'failed', errorCode: 'workspace-file.already-exists', params: { path: 'x' } });
    expect(store.canUndo(PROJECT)).toBe(false);
    expect(store.snapshot(PROJECT).clipboard).toEqual({ mode: 'cut', entry: entry('docs', 'directory') });
    api.moveWorkspaceEntry.mockResolvedValueOnce(entry('src/docs', 'directory'));
    expect((await store.pasteEntry(PROJECT, 'src')).status).toBe('done');
    expect(store.snapshot(PROJECT).clipboard).toBeNull();
  });

  it('does not consume newer clipboard contents when a move or its undo finishes', async () => {
    const { store } = await setup();
    const source = entry('src/a.txt', 'file');
    const newer = entry('src/b.txt', 'file');
    let finish!: (value: WorkspaceDirectoryEntryVm) => void;
    api.moveWorkspaceEntry.mockImplementationOnce(() => new Promise<WorkspaceDirectoryEntryVm>((resolve) => { finish = resolve; }));
    store.cutEntry(PROJECT, source);
    const moving = store.pasteEntry(PROJECT, 'dest');
    await vi.waitFor(() => expect(api.moveWorkspaceEntry).toHaveBeenCalledOnce());
    store.copyEntry(PROJECT, newer);
    finish(entry('dest/a.txt', 'file'));
    expect((await moving).status).toBe('done');
    expect(store.snapshot(PROJECT).clipboard).toEqual({ mode: 'copy', entry: newer });
    api.moveWorkspaceEntry.mockResolvedValueOnce(source);
    expect((await store.undo(PROJECT)).status).toBe('done');
    expect(store.snapshot(PROJECT).clipboard).toEqual({ mode: 'copy', entry: newer });
  });

  it.each(['create', 'copy', 'rename', 'move'] as const)('retries undo of %s after resolving a descendant save conflict', async (kind) => {
    const { store, mutations } = await setup();
    const source = entry('src/lib', 'directory');
    const folder = entry(kind === 'move' ? 'dest/lib' : kind === 'rename' ? 'src/dest' : 'dest', 'directory');
    if (kind === 'create') {
      await store.startDraft(PROJECT, '', 'directory');
      api.createWorkspaceEntry.mockResolvedValueOnce(folder);
      expect((await store.createEntry(PROJECT, 'dest')).status).toBe('done');
    } else if (kind === 'copy') {
      store.copyEntry(PROJECT, entry('src', 'directory'));
      api.copyWorkspaceEntry.mockResolvedValueOnce(folder);
      expect((await store.pasteEntry(PROJECT, '')).status).toBe('done');
    } else if (kind === 'rename') {
      api.renameWorkspaceEntry.mockResolvedValueOnce(folder).mockResolvedValueOnce(source);
      expect((await store.renameEntry(PROJECT, source, folder.name)).status).toBe('done');
    } else {
      store.cutEntry(PROJECT, source);
      api.moveWorkspaceEntry.mockResolvedValueOnce(folder).mockResolvedValueOnce(source);
      expect((await store.pasteEntry(PROJECT, 'dest')).status).toBe('done');
    }
    const mutationsBeforeUndo = mutations.length;
    const child = entry(`${folder.relativePath}/notes.txt`, 'file');
    const resource: FileWorkspaceResource = { kind: 'file', key: `file:${child.canonicalPath}`, projectId: PROJECT.projectId, workspacePath: null, scopeKey: 'test', title: child.name, attention: false, locator: { projectId: PROJECT.projectId, canonicalPath: child.canonicalPath, relativePath: child.relativePath, scope: 'workspace' }, target: null, targetRevision: 0 };
    api.readFileResource.mockResolvedValue({ kind: 'text', locator: resource.locator, name: child.name, content: 'disk', revision: { byteLength: 4, modifiedAtNs: '1', contentHash: 'disk' }, encoding: 'utf-8', language: 'text', editable: true, lineEnding: 'lf', limitationCode: null, externalAccessGrant: null });
    await fileContentStore.load(resource);
    try {
      fileContentStore.updateText(resource.key, 'unsaved draft');
      api.writeFileResource.mockRejectedValueOnce({ code: 'workspace-file.changed-on-disk' });
      api.deleteWorkspaceEntry.mockResolvedValue({ entry: folder, receiptId: 'trash' });
      expect(await store.undo(PROJECT)).toMatchObject({ status: 'failed', errorCode: 'workspace-file.unsaved-changes' });
      expect(api.deleteWorkspaceEntry).not.toHaveBeenCalled();
      expect(fileContentStore.snapshot(resource.key).snapshot).toMatchObject({ content: 'unsaved draft' });
      expect(fileContentStore.snapshot(resource.key).saveState.kind).toBe('conflict');
      expect(mutations).toHaveLength(mutationsBeforeUndo);
      expect(store.canUndo(PROJECT)).toBe(true);
      expect(await store.undo({ ...PROJECT, workspacePath: 'D:/worktree' })).toEqual({ status: 'skipped' });
      await fileContentStore.reload(resource.key);
      if (kind === 'rename' || kind === 'move') {
        expect(await store.undo(PROJECT)).toEqual({ status: 'done', entry: source });
        const inverse = kind === 'rename' ? api.renameWorkspaceEntry : api.moveWorkspaceEntry;
        expect(inverse).toHaveBeenCalledTimes(2);
        expect(inverse).toHaveBeenLastCalledWith(PROJECT, folder.relativePath, kind === 'rename' ? source.name : 'src');
        expect(mutations.at(-1)).toEqual({ kind: 'moved', root: PROJECT, from: folder, to: source });
      } else {
        expect((await store.undo(PROJECT)).status).toBe('done');
        expect(api.deleteWorkspaceEntry).toHaveBeenCalledExactlyOnceWith(PROJECT, folder.relativePath);
      }
      expect(store.canUndo(PROJECT)).toBe(false);
    } finally { await fileContentStore.release(resource.key); }
  });

  it.each(['rename', 'move', 'undo rename', 'undo move'] as const)('%s protects descendant edits before flush completes and until the IPC settles', async (kind) => {
    const { store, mutations } = await setup();
    const rename = kind.endsWith('rename');
    const undo = kind.startsWith('undo');
    const command = rename ? api.renameWorkspaceEntry : api.moveWorkspaceEntry;
    const from = entry('src', 'directory');
    const to = entry(rename ? 'renamed' : 'dest/src', 'directory');
    const forward = () => {
      if (rename) return store.renameEntry(PROJECT, from, to.name);
      store.cutEntry(PROJECT, from);
      return store.pasteEntry(PROJECT, 'dest');
    };
    if (undo) {
      command.mockResolvedValueOnce(to);
      expect((await forward()).status).toBe('done');
    }
    const [source, destination] = undo ? [to, from] : [from, to];
    const child = textResource(`${source.relativePath}/notes.md`);
    const late = textResource(`${source.relativePath}/late.txt`);
    const sibling = textResource(`${source.relativePath}-other/notes.md`);
    const otherProject = textResource(`${source.relativePath}/notes.md`, 'other');
    const moved = textResource(`${destination.relativePath}/notes.md`);
    let disk = 'original';
    const revision = () => ({ byteLength: disk.length, modifiedAtNs: '1', contentHash: disk });
    api.readFileResource.mockImplementation(async (_root, path) => textSnapshot(
      [child, late, sibling, moved].find((file) => file.locator.canonicalPath === path)!, disk,
    ));
    let finishSave!: () => void;
    api.writeFileResource.mockImplementationOnce(async ({ content }) => {
      await new Promise<void>((resolve) => { finishSave = resolve; });
      disk = content;
      return revision();
    }).mockImplementation(async ({ content }) => { disk = content; return revision(); });
    let reachedIpc!: () => void;
    const inFlight = new Promise<void>((resolve) => { reachedIpc = resolve; });
    let finishMutation!: (to: WorkspaceDirectoryEntryVm) => void;
    command.mockImplementationOnce(() => new Promise((resolve) => { finishMutation = resolve; reachedIpc(); }));
    try {
      await Promise.all([child, sibling, otherProject].map((file) => fileContentStore.load(file)));
      fileContentStore.updateText(child.key, 'accepted before relocation');
      const mutation = undo ? store.undo(PROJECT) : forward();
      fileContentStore.updateText(child.key, 'while flushing');
      expect.soft(fileContentStore.snapshot(child.key).localRevision).toBe(1);
      finishSave();
      await inFlight;
      expect.soft(await fileContentStore.forceOverwrite(child.key)).toBe(false);
      expect.soft(api.writeFileResource).toHaveBeenCalledTimes(1);
      await fileContentStore.load(late);
      fileContentStore.updateText(child.key, 'while moving');
      fileContentStore.updateText(late.key, 'opened during relocation');
      fileContentStore.updateText(sibling.key, 'sibling draft');
      fileContentStore.updateText(otherProject.key, 'independent project draft');
      expect.soft(fileContentStore.snapshot(late.key).localRevision).toBe(0);
      // A call accepted by the content store must still be recoverable after the path changes.
      const lastAccepted = fileContentStore.snapshot(child.key).snapshot;
      finishMutation(destination);
      expect(await mutation).toEqual({ status: 'done', entry: destination });
      expect(mutations.at(-1)).toEqual({ kind: 'moved', root: PROJECT, from: source, to: destination });
      expect(fileContentStore.snapshot(child.key).status).toBe('idle');
      await fileContentStore.load(moved);
      expect(lastAccepted).toMatchObject({ content: 'accepted before relocation' });
      expect(fileContentStore.snapshot(moved.key).snapshot).toMatchObject({ content: 'accepted before relocation' });
      expect(fileContentStore.snapshot(sibling.key).snapshot).toMatchObject({ content: 'sibling draft' });
      expect(fileContentStore.snapshot(otherProject.key).snapshot).toMatchObject({ content: 'independent project draft' });
      fileContentStore.updateText(moved.key, 'edit at new path');
      expect(await fileContentStore.flush(moved.key)).toBe(true);
      expect(api.writeFileResource).toHaveBeenLastCalledWith(expect.objectContaining({
        canonicalPath: moved.locator.canonicalPath, content: 'edit at new path',
      }));
    } finally {
      await Promise.all([child, late, sibling, otherProject, moved].map((file) => fileContentStore.release(file.key)));
    }
  });

  it.each(['create', 'copy'] as const)('undo %s keeps the subtree sealed during trash IPC and retries a failed deletion', async (kind) => {
    const { store, mutations } = await setup();
    const folder = entry('created', 'directory');
    if (kind === 'create') {
      await store.startDraft(PROJECT, '', 'directory');
      api.createWorkspaceEntry.mockResolvedValueOnce(folder);
      await store.createEntry(PROJECT, folder.name);
    } else {
      store.copyEntry(PROJECT, entry('src', 'directory'));
      api.copyWorkspaceEntry.mockResolvedValueOnce(folder);
      await store.pasteEntry(PROJECT, '');
    }
    const child = textResource(`${folder.name}/notes.txt`);
    const snapshot = textSnapshot(child, 'disk');
    api.readFileResource.mockResolvedValueOnce(snapshot);
    api.writeFileResource.mockResolvedValue(snapshot.revision);
    let fail!: () => void;
    api.deleteWorkspaceEntry.mockImplementationOnce(() => new Promise((_resolve, reject) => { fail = () => reject({ code: 'workspace-file.write-failed' }); }));
    try {
      await fileContentStore.load(child);
      fileContentStore.updateText(child.key, 'accepted before undo');
      const undo = store.undo(PROJECT);
      await vi.waitFor(() => expect(api.deleteWorkspaceEntry).toHaveBeenCalledOnce());
      expect.soft(fileContentStore.updateText(child.key, 'while removing')).toBe(false);
      fail();
      expect(await undo).toMatchObject({ status: 'failed', errorCode: 'workspace-file.write-failed' });
      expect.soft(fileContentStore.snapshot(child.key).snapshot).toMatchObject({ content: 'accepted before undo' });
      expect(mutations).toEqual([]);
      expect(store.canUndo(PROJECT)).toBe(true);
      expect(fileContentStore.updateText(child.key, 'after failed undo')).toBe(true);
      api.deleteWorkspaceEntry.mockResolvedValueOnce({ entry: folder, receiptId: 'trash' });
      expect((await store.undo(PROJECT)).status).toBe('done');
      expect(api.writeFileResource).toHaveBeenLastCalledWith(expect.objectContaining({ content: 'after failed undo' }));
      expect(mutations).toEqual([{ root: PROJECT, kind: 'removed', entry: folder }]);
      expect(fileContentStore.snapshot(child.key).status).toBe('idle');
      expect(store.canUndo(PROJECT)).toBe(false);
    } finally { await fileContentStore.release(child.key); }
  });

  it('keeps the accepted draft when a pre-edit disk read returns during a failed relocation flush', async () => {
    const { store } = await setup();
    const source = entry('notes.txt', 'file');
    const file = textResource(source.relativePath);
    const snapshot = textSnapshot(file, 'disk');
    let finishRead!: () => void;
    let failSave!: () => void;
    api.readFileResource.mockResolvedValueOnce(snapshot).mockImplementationOnce(() => new Promise((resolve) => { finishRead = () => resolve(snapshot); }));
    api.writeFileResource.mockImplementationOnce(() => new Promise((_resolve, reject) => { failSave = () => reject({ code: 'workspace-file.changed-on-disk' }); }));
    try {
      await fileContentStore.load(file);
      const earlierRead = fileContentStore.reconcile(file.key);
      fileContentStore.updateText(file.key, 'accepted draft');
      const relocation = store.renameEntry(PROJECT, source, 'moved.txt');
      finishRead();
      await earlierRead;
      failSave();
      expect(await relocation).toMatchObject({ status: 'failed', errorCode: 'workspace-file.unsaved-changes' });
      expect(api.renameWorkspaceEntry).not.toHaveBeenCalled();
      expect(fileContentStore.snapshot(file.key).snapshot).toMatchObject({ content: 'accepted draft' });
      expect(fileContentStore.snapshot(file.key).saveState.kind).toBe('conflict');
      expect(fileContentStore.updateText(file.key, 'recoverable after conflict')).toBe(true);
    } finally { await fileContentStore.release(file.key); }
  });

  it.each(['rename', 'move'] as const)('consumes a %s undo when its source no longer exists', async (kind) => {
    const store = await readyStore();
    const source = entry('src/a.ts', 'file');
    const inverse = kind === 'rename' ? api.renameWorkspaceEntry : api.moveWorkspaceEntry;
    inverse.mockResolvedValueOnce(entry(kind === 'rename' ? 'src/b.ts' : 'dest/a.ts', 'file'))
      .mockRejectedValueOnce({ code: 'workspace-file.not-found' });
    if (kind === 'rename') {
      await store.renameEntry(PROJECT, source, 'b.ts');
    } else {
      store.cutEntry(PROJECT, source);
      await store.pasteEntry(PROJECT, 'dest');
    }
    expect(await store.undo(PROJECT)).toMatchObject({ status: 'failed', errorCode: 'workspace-file.not-found' });
    expect(await store.undo(PROJECT)).toEqual({ status: 'skipped' });
    expect(inverse).toHaveBeenCalledTimes(2);
  });

  it('scopes file-name search to a folder and clears the scope with the query', async () => {
    const { store } = await setup();
    api.searchWorkspaceFiles.mockResolvedValue({ requestId: 'project-1:1', entries: [], truncated: false });
    store.setSearchScope(PROJECT, 'src/');
    expect(store.snapshot(PROJECT).searchScope).toBe('src');
    expect(store.snapshot(PROJECT).searchStatus).toBe('idle');
    store.setSearchQuery(PROJECT, 'a');
    await vi.waitFor(() => expect(api.searchWorkspaceFiles).toHaveBeenCalled(), { timeout: 2_000 });
    expect(api.searchWorkspaceFiles).toHaveBeenCalledWith(PROJECT, 'a', expect.any(String), 500, 'src');
    await store.revealFile(PROJECT, 'src/a.ts').catch(() => undefined);
    expect(store.snapshot(PROJECT).searchScope).toBeNull();
  });
});
