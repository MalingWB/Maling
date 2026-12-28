import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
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

import { FileContentStore } from '@/components/workspace/files/file-content-store';
import { prepareWorkspaceFileHandoff, acceptWorkspaceFileHandoff } from '@/components/workspace/files/file-handoff';
import { FALLBACK_WORKSPACE_FILES } from '@/components/workspace/workspace-layout';
import type { FileWorkspaceResource } from '@/components/workspace/right-workspace-context';
import type { DocumentFileSnapshotVm, ExternalFileAccessGrantVm, FileRevisionVm, TextFileSnapshotVm, WorkspaceFileChangedEventVm } from '@/types';

const revision = (hash: string): FileRevisionVm => ({ byteLength: 5, modifiedAtNs: hash, contentHash: hash });
const resource: FileWorkspaceResource = {
  kind: 'file',
  key: 'file:project-1:D:/repo/file.txt',
  scopeKey: 'draft:project-1',
  projectId: 'project-1',
  workspacePath: null,
  title: 'file.txt',
  attention: false,
  locator: { projectId: 'project-1', canonicalPath: 'D:/repo/file.txt', relativePath: 'file.txt', scope: 'workspace' },
  target: null,
  targetRevision: 0,
};

const MAIN_ROOT = { projectId: 'project-1', workspacePath: null };
const WORKTREE_ROOT = { projectId: 'project-1', workspacePath: 'D:/repo/.wt/a' };

function snapshot(content = 'start', disk = revision('disk-1')): TextFileSnapshotVm {
  return {
    kind: 'text',
    locator: resource.locator,
    name: 'file.txt',
    revision: disk,
    content,
    encoding: 'utf-8',
    language: 'text',
    lineEnding: 'lf',
    editable: true,
    limitationCode: null,
    externalAccessGrant: null,
  };
}

const externalGrant = (token: string): ExternalFileAccessGrantVm => ({
  token,
  permissions: ['read', 'write'],
  expiresAtMs: String(Date.now() + 30 * 60 * 1_000),
});

const externalResource: FileWorkspaceResource = {
  ...resource,
  key: 'file:project-1:d:/outside/file.txt',
  locator: {
    projectId: 'project-1',
    canonicalPath: 'D:/outside/file.txt',
    relativePath: null,
    scope: 'external',
  },
};

function externalSnapshot(content = 'outside', grant = externalGrant('grant-1')): TextFileSnapshotVm {
  return {
    ...snapshot(content),
    locator: externalResource.locator,
    externalAccessGrant: grant,
  };
}

const bigPdf = (name: string, byteLength: number): DocumentFileSnapshotVm => ({
  kind: 'document',
  locator: { ...resource.locator, canonicalPath: `D:/repo/${name}`, relativePath: name },
  name,
  revision: { byteLength, modifiedAtNs: 'pdf-1', contentHash: 'pdf-1' },
  format: 'pdf',
  mimeType: 'application/pdf',
  byteLength,
  previewGrant: previewGrant(`grant-${name}`),
  externalAccessGrant: null,
});

const pdfResource = (name: string): FileWorkspaceResource => ({
  ...resource,
  key: `file:project-1:D:/repo/${name}`,
  title: name,
  locator: { ...resource.locator, canonicalPath: `D:/repo/${name}`, relativePath: name },
});

function createStore() {
  const store = new FileContentStore();
  store.configure({ ...FALLBACK_WORKSPACE_FILES, autoSaveDelayMs: 300 });
  return store;
}

const previewGrant = (token: string, expiresInMs = 5 * 60 * 1_000) => ({
  token,
  expiresAtMs: String(Date.now() + expiresInMs),
});

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  api.readFileResource.mockReset().mockResolvedValue(snapshot());
  api.resolveMarkdownImage.mockResolvedValue({
    kind: 'ready',
    canonicalPath: 'D:/repo/image.png',
    previewGrant: previewGrant('preview-1'),
    mimeType: 'image/png',
    width: 640,
    height: 360,
    animated: false,
  });
  api.writeFileResource.mockResolvedValue(revision('disk-next'));
  api.releaseExternalFileAccess.mockResolvedValue(undefined);
  api.releaseWorkspaceFilePreview.mockResolvedValue(undefined);
  api.startWorkspaceFileWatch.mockResolvedValue(undefined);
  api.stopWorkspaceFileWatch.mockResolvedValue(undefined);
  api.subscribeWorkspaceFileChanges.mockResolvedValue(() => {});
  api.renewExternalFileAccess.mockResolvedValue(externalGrant('grant-renewed'));
});

afterEach(() => vi.useRealTimers());

describe('FileContentStore autosave contract', () => {
  it('keeps a document snapshot open even when the file on disk exceeds the text cache budget', async () => {
    // A PDF/DOCX entry holds a grant, not bytes; its viewer bounds its own memory. Counting the
    // file size against the text budget evicted the entry that was just installed, and the open
    // tab spun on "loading" forever.
    const store = createStore();
    expect(FALLBACK_WORKSPACE_FILES.contentCacheMaxBytes).toBeLessThan(20 * 1024 * 1024);
    api.readFileResource.mockImplementation(async (root, canonicalPath) => (String(canonicalPath).endsWith('.pdf')
      ? bigPdf('manual.pdf', 20 * 1024 * 1024)
      : snapshot()));
    await store.load(resource);
    const pdf = pdfResource('manual.pdf');
    await store.load(pdf);
    expect(store.snapshot(pdf.key).status).toBe('ready');
    expect(store.snapshot(pdf.key).snapshot?.kind).toBe('document');
    expect(api.releaseWorkspaceFilePreview).not.toHaveBeenCalledWith('grant-manual.pdf');
    // Text entries are still evicted by the byte budget.
    const nineMegabytes = (hash: string): FileRevisionVm => ({ byteLength: 9 * 1024 * 1024, modifiedAtNs: hash, contentHash: hash });
    api.readFileResource.mockImplementation(async () => snapshot('x'.repeat(9 * 1024 * 1024), nineMegabytes('big-1')));
    const bigText = { ...resource, key: 'file:project-1:D:/repo/big.txt', locator: { ...resource.locator, canonicalPath: 'D:/repo/big.txt', relativePath: 'big.txt' } };
    await store.load(bigText);
    const another = { ...bigText, key: 'file:project-1:D:/repo/big2.txt', locator: { ...resource.locator, canonicalPath: 'D:/repo/big2.txt', relativePath: 'big2.txt' } };
    await store.load(another);
    expect(store.snapshot(bigText.key).status).toBe('idle');
    expect(store.snapshot(pdf.key).status).toBe('ready');
  });

  it.each(['pdf', 'docx'] as const)('renews an unchanged %s three times and releases only retired leases', async (format) => {
    const store = createStore();
    const file = pdfResource(`guide.${format}`);
    let reads = 0;
    api.readFileResource.mockImplementation(async () => ({ ...bigPdf(file.title, 2048), format, previewGrant: previewGrant(`lease-${++reads}`, 61_000) }));
    await store.load(file);
    const initial = store.snapshot(file.key).contentRevision;
    await vi.advanceTimersByTimeAsync(3000);
    expect(reads).toBe(4);
    expect(store.snapshot(file.key)).toMatchObject({ contentRevision: initial, snapshot: { previewGrant: { token: 'lease-4' } } });
    expect(api.releaseWorkspaceFilePreview.mock.calls.flat()).toEqual(['lease-1', 'lease-2', 'lease-3']);
    await store.close(file.key);
    await vi.advanceTimersByTimeAsync(100_000);
    expect(reads).toBe(4);
    expect(api.releaseWorkspaceFilePreview.mock.calls.flat()).toEqual(['lease-1', 'lease-2', 'lease-3', 'lease-4']);
  });

  it('refreshes an expired cached preview once after sleep without rereading healthy leases', async () => {
    const store = createStore(), file = pdfResource('sleep.pdf');
    const original = bigPdf(file.title, 2048);
    let resolve!: (snapshot: DocumentFileSnapshotVm) => void;
    api.readFileResource.mockResolvedValueOnce(original).mockReturnValueOnce(new Promise(r => { resolve = r; }));
    await store.load(file);
    await store.load(file);
    expect(api.readFileResource).toHaveBeenCalledTimes(1);
    vi.setSystemTime(Number(original.previewGrant.expiresAtMs) + 1); // wake before delayed timers fire
    const p1 = store.load(file), p2 = store.load(file);
    expect(api.readFileResource).toHaveBeenCalledTimes(2);
    const fresh = { ...original, previewGrant: previewGrant('awake') };
    resolve(fresh);
    await Promise.all([p1, p2]);
    expect(store.snapshot(file.key).snapshot).toEqual(fresh);
    expect(api.releaseWorkspaceFilePreview.mock.calls.flat()).toEqual([original.previewGrant.token]);
    await store.close(file.key);
  });

  it('retains the installed preview on failure, retries, and accepts changed content', async () => {
    const store = createStore();
    const file = pdfResource('guide.pdf');
    const doc = bigPdf(file.title, 2048);
    api.readFileResource.mockResolvedValueOnce({ ...doc, previewGrant: previewGrant('old', 61_000) })
      .mockRejectedValueOnce({ code: 'workspace-file.read-failed' })
      .mockResolvedValueOnce({ ...doc, revision: revision('replacement'), previewGrant: previewGrant('new') });
    await store.load(file);
    const initial = store.snapshot(file.key).contentRevision;
    await vi.advanceTimersByTimeAsync(1000);
    expect(store.snapshot(file.key)).toMatchObject({ status: 'ready', contentRevision: initial, snapshot: { previewGrant: { token: 'old' } } });
    expect(api.releaseWorkspaceFilePreview).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(15_000);
    expect(store.snapshot(file.key)).toMatchObject({ status: 'ready', contentRevision: initial + 1, snapshot: { previewGrant: { token: 'new' } } });
    expect(api.releaseWorkspaceFilePreview.mock.calls.flat()).toEqual(['old']);
    await store.close(file.key);
  });

  it('does not roll an external grant back when a preview read finishes after grant rotation', async () => {
    const store = createStore(), file = pdfResource('external.pdf');
    const doc = { ...bigPdf(file.title, 2048), externalAccessGrant: { ...externalGrant('outside'), expiresAtMs: String(Date.now() + 61_000) } };
    let finish!: (snapshot: DocumentFileSnapshotVm) => void;
    api.readFileResource.mockResolvedValueOnce(doc).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    await store.load(file);
    const pending = store.reconcile(file.key);
    await vi.advanceTimersByTimeAsync(1000);
    expect(store.externalAccessToken(file.key)).toBe('grant-renewed');
    finish({ ...doc, previewGrant: previewGrant('next-preview') });
    await pending;
    expect(store.externalAccessToken(file.key)).toBe('grant-renewed');
    await store.close(file.key);
    expect(api.releaseExternalFileAccess.mock.calls.flat()).toEqual(['grant-renewed']);
  });

  it('reclaims a late external renewal without modifying a reopened document', async () => {
    const store = createStore(), file = pdfResource('external.pdf');
    const doc = { ...bigPdf(file.title, 2048), externalAccessGrant: { ...externalGrant('outside'), expiresAtMs: String(Date.now() + 61_000) } };
    let finish!: (grant: ExternalFileAccessGrantVm) => void;
    api.renewExternalFileAccess.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    api.readFileResource.mockResolvedValueOnce(doc).mockResolvedValueOnce({ ...doc, externalAccessGrant: externalGrant('reopened') });
    await store.load(file);
    await vi.advanceTimersByTimeAsync(1000);
    await store.close(file.key);
    await store.load(file);
    finish(externalGrant('late'));
    await Promise.resolve();
    expect(store.externalAccessToken(file.key)).toBe('reopened');
    expect(api.releaseExternalFileAccess.mock.calls.flat()).toEqual(['outside', 'late']);
    await store.close(file.key);
  });

  it('reclaims a late preview after a close and reopen without revoking the live token', async () => {
    const store = createStore();
    const file = pdfResource('guide.pdf');
    const doc = bigPdf(file.title, 2048);
    let finish!: (doc: DocumentFileSnapshotVm) => void;
    api.readFileResource.mockReturnValueOnce(new Promise(resolve => { finish = resolve; })).mockResolvedValueOnce(doc);
    const pending = store.load(file);
    await store.close(file.key);
    await store.load(file);
    finish({ ...doc, previewGrant: previewGrant('late') });
    await pending;
    expect(store.snapshot(file.key).snapshot).toEqual(doc);
    expect(api.releaseWorkspaceFilePreview.mock.calls.flat()).toEqual(['late']);
    api.readFileResource.mockResolvedValueOnce(doc);
    await store.reconcile(file.key);
    expect(api.releaseWorkspaceFilePreview.mock.calls.flat()).toEqual(['late']);
    await store.close(file.key);
  });

  it('shares the first page with its mounted viewer after reconciling unchanged bytes', async () => {
    const store = createStore(), file = pdfResource('same.csv');
    const table = { activeSheet: '', sheets: [], columns: ['A'], rows: [[{ kind: 'text', value: 'first' }]], offset: 0, totalRows: null, truncated: true };
    const original = { ...snapshot(), kind: 'table', mimeType: 'text/csv', table };
    api.readFileResource.mockResolvedValueOnce(original).mockResolvedValueOnce(structuredClone(original));
    await store.load(file);
    const before = store.snapshot(file.key);
    await store.reconcile(file.key);
    const after = store.snapshot(file.key);
    expect(after.contentRevision).toBe(before.contentRevision);
    expect(after.snapshot?.kind === 'table' && after.snapshot.table).toBe(table);
  });

  it('never evicts an admitted table into a reread loop when pinned drafts exhaust the cache', async () => {
    const store = createStore();
    store.configure({ ...FALLBACK_WORKSPACE_FILES, contentCacheMaxBytes: 4096, contentCacheEntries: 1 });
    api.readFileResource.mockResolvedValueOnce(snapshot('x'.repeat(4096), { ...revision('draft'), byteLength: 4096 }));
    await store.load(resource);
    store.updateText(resource.key, 'unsaved');
    const file = pdfResource('pinned.csv');
    api.readFileResource.mockResolvedValueOnce({ ...snapshot(), kind: 'table', mimeType: 'text/csv', table: {
      activeSheet: '', sheets: [], columns: [], rows: [[{ kind: 'text', value: 'fits' }]], offset: 0, totalRows: null, truncated: false,
    } });
    await store.load(file);
    await store.load(file);
    expect(api.readFileResource).toHaveBeenCalledTimes(2);
    expect(store.snapshot(file.key).snapshot?.kind).toBe('table');
    expect(store.snapshot(resource.key)).toMatchObject({ snapshot: { content: 'unsaved' }, saveState: { kind: 'scheduled' } });
  });

  it('does not evict the visible table when a background lease renews at zero cache cost', async () => {
    const store = createStore(), doc = pdfResource('background.pdf'), file = pdfResource('visible.csv');
    store.configure({ ...FALLBACK_WORKSPACE_FILES, contentCacheMaxBytes: 4096, autoSaveDelayMs: 60_000 });
    const pdf = bigPdf(doc.title, 2048);
    api.readFileResource.mockResolvedValueOnce({ ...pdf, previewGrant: previewGrant('old', 61_000) })
      .mockResolvedValueOnce(snapshot('x'.repeat(4096), { ...revision('draft'), byteLength: 4096 }))
      .mockResolvedValueOnce({ ...snapshot(), kind: 'table', mimeType: 'text/csv', table: {
        activeSheet: '', sheets: [], columns: [], rows: [[{ kind: 'text', value: 'visible' }]], offset: 0, totalRows: null, truncated: false,
      } })
      .mockResolvedValueOnce({ ...pdf, previewGrant: previewGrant('new') });
    await store.load(doc);
    await store.load(resource);
    store.updateText(resource.key, 'draft');
    await store.load(file);
    expect(store.snapshot(file.key).snapshot?.kind).toBe('table');
    await vi.advanceTimersByTimeAsync(1_000);
    expect(store.snapshot(doc.key).snapshot).toMatchObject({ previewGrant: { token: 'new' } });
    expect(store.snapshot(file.key).snapshot?.kind).toBe('table');
    expect(store.snapshot(resource.key).saveState.kind).toBe('scheduled');
  });

  it('budgets table first pages, not compressed file sizes, and does not reload an oversized page', async () => {
    const store = createStore();
    store.configure({ ...FALLBACK_WORKSPACE_FILES, contentCacheMaxBytes: 4096 });
    const table = (width: number) => ({ ...snapshot(), kind: 'table', mimeType: 'text/csv', table: {
      activeSheet: '', sheets: [], columns: ['name'], rows: [[{ kind: 'text', value: 'x'.repeat(width) }]], offset: 0, totalRows: null, truncated: false,
    } });
    const a = pdfResource('a.csv'), b = pdfResource('b.csv');
    api.readFileResource.mockResolvedValueOnce(table(1400)).mockResolvedValueOnce(table(1400));
    await store.load(a);
    await store.load(b);
    expect(store.snapshot(a.key).status).toBe('idle');
    expect(store.snapshot(b.key).snapshot?.kind).toBe('table');
    api.readFileResource.mockResolvedValueOnce(table(5000));
    await store.load(a);
    await store.load(a);
    expect(store.snapshot(a.key)).toMatchObject({ status: 'ready', snapshot: { kind: 'unsupported', limitationCode: 'workspace-file.table-too-large' } });
    expect(api.readFileResource).toHaveBeenCalledTimes(3);
  });

  it('hands off a saved file using its locator and reading position without transferring document text', async () => {
    const source = createStore();
    const destination = createStore();
    await source.load(resource);
    source.updateText(resource.key, 'updated document');
    const selection = { ranges: [{ anchor: 2, head: 5 }], main: 0 };
    source.persistEditorState(resource.key, { doc: 'updated document', selection }, undefined, null, 28);
    api.writeFileResource.mockResolvedValueOnce(revision('saved'));
    const handoff = await prepareWorkspaceFileHandoff(resource, source);
    expect(api.writeFileResource).toHaveBeenCalledWith(expect.objectContaining({ expectedRevision: revision('disk-1') }));
    expect(JSON.stringify(handoff)).not.toContain('updated document');
    api.readFileResource.mockResolvedValueOnce(snapshot('updated document', revision('saved')));
    await acceptWorkspaceFileHandoff(handoff, destination);
    expect(destination.editorState(resource.key)).toEqual({ doc: 'updated document', selection });
    expect(destination.editorScrollTop(resource.key)).toBe(28);
    api.readFileResource.mockResolvedValueOnce(snapshot('x', revision('newer')));
    await acceptWorkspaceFileHandoff(handoff, destination);
    expect(destination.editorState(resource.key)).toBeNull();
  });

  it('keeps the original draft and refuses handoff on a revision conflict', async () => {
    const source = createStore();
    await source.load(resource);
    source.updateText(resource.key, 'local draft');
    api.writeFileResource.mockRejectedValueOnce({ code: 'workspace-file.changed-on-disk' });
    await expect(prepareWorkspaceFileHandoff(resource, source)).rejects.toMatchObject({ code: 'workspace-file.changed-on-disk' });
    expect(source.snapshot(resource.key).snapshot).toMatchObject({ content: 'local draft' });
    expect(source.snapshot(resource.key).saveState.kind).toBe('conflict');
  });

  it('preserves a conflicting draft in the receiving window before reloading the file', async () => {
    const source = createStore();
    const destination = createStore();
    await source.load(resource);
    await destination.load(resource);
    const handoff = await prepareWorkspaceFileHandoff(resource, source);
    destination.updateText(resource.key, 'pending at destination');
    api.writeFileResource.mockRejectedValueOnce({ code: 'workspace-file.changed-on-disk' });
    const reads = api.readFileResource.mock.calls.length;
    await expect(acceptWorkspaceFileHandoff(handoff, destination)).rejects.toMatchObject({ code: 'workspace-file.changed-on-disk' });
    expect(api.readFileResource).toHaveBeenCalledTimes(reads);
    expect(destination.snapshot(resource.key).snapshot).toMatchObject({ content: 'pending at destination' });
  });

  it('keeps image transforms per file without publishing content updates and releases them on close', async () => {
    const store = createStore();
    const other = { ...resource, key: 'file:project-1:D:/repo/other.txt', locator: { ...resource.locator, canonicalPath: 'D:/repo/other.txt' } };
    await store.load(resource);
    await store.load(other);
    const entry = store.snapshot(resource.key);
    const view = { scale: 1.35, positionX: -30, positionY: -20 };
    store.persistImageViewState(resource.key, view);
    expect(store.imageViewState(resource.key)).toEqual(view);
    expect(store.imageViewState(other.key)).toBeNull();
    expect(store.snapshot(resource.key)).toBe(entry);
    await store.release(resource.key);
    expect(store.imageViewState(resource.key)).toBeNull();
    await store.release(other.key);
  });

  it('coalesces rapid edits for 300ms and writes only the latest content', async () => {
    const store = createStore();
    await store.load(resource);
    store.updateText(resource.key, 'first');
    store.updateText(resource.key, 'latest');

    await vi.advanceTimersByTimeAsync(299);
    expect(api.writeFileResource).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);

    expect(api.writeFileResource).toHaveBeenCalledTimes(1);
    expect(api.writeFileResource.mock.calls[0]?.[0].content).toBe('latest');
    expect(store.snapshot(resource.key).saveState.kind).toBe('clean');
  });

  it('flushes and then releases open files below a renamed or deleted folder', async () => {
    const store = createStore();
    await store.load(resource);
    store.updateText(resource.key, 'pending edit');

    expect(store.hasUnsavedWithin('project-1', 'D:/repo')).toBe(true);
    expect(store.hasUnsavedWithin('project-1', 'D:/rep')).toBe(false);
    expect(store.hasUnsavedWithin('project-2', 'D:/repo')).toBe(false);

    await expect(store.flushWithin('project-1', 'D:\\repo')).resolves.toBe(true);
    expect(api.writeFileResource.mock.calls[0]?.[0].content).toBe('pending edit');
    expect(store.hasUnsavedWithin('project-1', 'D:/repo')).toBe(false);

    await store.releaseWithin('project-1', 'd:/REPO');
    expect(store.snapshot(resource.key).status).toBe('idle');
  });

  it('serializes a newer edit behind an in-flight write without losing it', async () => {
    const store = createStore();
    await store.load(resource);
    let finishFirst!: (revision: FileRevisionVm) => void;
    const firstWrite = new Promise<FileRevisionVm>((resolve) => { finishFirst = resolve; });
    api.writeFileResource
      .mockImplementationOnce(() => firstWrite)
      .mockResolvedValueOnce(revision('disk-3'));

    store.updateText(resource.key, 'first');
    const saving = store.flush(resource.key);
    await Promise.resolve();
    expect(api.writeFileResource).toHaveBeenCalledTimes(1);

    store.updateText(resource.key, 'second');
    finishFirst(revision('disk-2'));
    await saving;

    expect(api.writeFileResource).toHaveBeenCalledTimes(2);
    expect(api.writeFileResource.mock.calls[1]?.[0].content).toBe('second');
    expect(store.snapshot(resource.key).snapshot?.kind === 'text' && store.snapshot(resource.key).snapshot.content).toBe('second');
  });

  it('keeps a conflicted tab open when close cannot flush safely', async () => {
    const store = createStore();
    await store.load(resource);
    api.writeFileResource.mockRejectedValueOnce({ code: 'workspace-file.changed-on-disk' });
    store.updateText(resource.key, 'local edit');

    await expect(store.close(resource.key)).resolves.toBe(false);
    expect(store.snapshot(resource.key).saveState.kind).toBe('conflict');
    expect(store.snapshot(resource.key).status).toBe('ready');

    api.writeFileResource.mockClear();
    store.updateText(resource.key, 'newer local edit');
    await vi.advanceTimersByTimeAsync(1_000);
    expect(store.snapshot(resource.key).saveState.kind).toBe('conflict');
    expect(api.writeFileResource).not.toHaveBeenCalled();
  });

  it('persists undo and redo results through the same content update contract', async () => {
    const store = createStore();
    await store.load(resource);
    store.updateText(resource.key, 'typed');
    store.updateText(resource.key, 'start');
    await store.flush(resource.key);
    store.updateText(resource.key, 'typed');
    await store.flush(resource.key);

    expect(api.writeFileResource.mock.calls.map((call) => call[0].content)).toEqual(['start', 'typed']);
  });

  it('creates a new undo boundary when disk content is reloaded', async () => {
    const store = createStore();
    await store.load(resource);
    const previousContentRevision = store.snapshot(resource.key).contentRevision;
    store.persistEditorState(resource.key, { history: ['old'] }, previousContentRevision);
    api.readFileResource.mockResolvedValueOnce(snapshot('disk replacement', revision('disk-2')));

    await store.load(resource, false, true);
    store.persistEditorState(resource.key, { history: ['stale cleanup'] }, previousContentRevision);

    expect(store.editorState(resource.key)).toBeNull();
    expect(store.snapshot(resource.key).snapshot?.kind === 'text'
      && store.snapshot(resource.key).snapshot.content).toBe('disk replacement');
  });

  it('keeps the editor instance when a clean reload returns the same bytes', async () => {
    const store = createStore();
    await store.load(resource);
    const previousContentRevision = store.snapshot(resource.key).contentRevision;
    store.persistEditorState(resource.key, { history: ['kept'] }, previousContentRevision);
    api.readFileResource.mockResolvedValueOnce(snapshot('start', revision('disk-1')));

    await store.load(resource, false, true, true);

    expect(store.snapshot(resource.key).contentRevision).toBe(previousContentRevision);
    expect(store.editorState(resource.key)).toEqual({ history: ['kept'] });
    store.persistEditorState(resource.key, { history: ['still-current'] }, previousContentRevision);
    expect(store.editorState(resource.key)).toEqual({ history: ['still-current'] });
  });

  it('keeps the reading position across a same-byte reload and drops it when disk content changes', async () => {
    const store = createStore();
    await store.load(resource);
    const previousContentRevision = store.snapshot(resource.key).contentRevision;
    const readingAnchor = {
      position: 120,
      blockOffsetTop: 8,
      blockRange: { from: 100, to: 140 },
      widgetRange: null,
      widgetAnchor: null,
    };
    store.persistEditorState(resource.key, { history: ['kept'] }, previousContentRevision, readingAnchor, 480);
    store.consumeLocationTarget(resource.key, 4);

    api.readFileResource.mockResolvedValueOnce(snapshot('start', revision('disk-1')));
    await store.load(resource, false, true, true);

    expect(store.editorViewport(resource.key)).toEqual(readingAnchor);
    expect(store.editorScrollTop(resource.key)).toBe(480);
    expect(store.consumedLocationTarget(resource.key)).toBe(4);

    api.readFileResource.mockResolvedValueOnce(snapshot('disk replacement', revision('disk-2')));
    await store.load(resource, false, true);
    store.persistEditorState(resource.key, { history: ['stale'] }, previousContentRevision, readingAnchor);

    expect(store.editorViewport(resource.key)).toBeNull();
    expect(store.editorScrollTop(resource.key)).toBe(0);
    expect(store.consumedLocationTarget(resource.key)).toBe(0);
    expect(store.editorState(resource.key)).toBeNull();
  });

  it('does not flash loading or drop the scroll offset when a watched file is opened again', async () => {
    const store = createStore();
    await store.startRootWatch(MAIN_ROOT);
    await store.load(resource);
    const contentRevision = store.snapshot(resource.key).contentRevision;
    store.persistEditorState(resource.key, { history: ['kept'] }, contentRevision, null, 480);
    await store.stopRootWatch(MAIN_ROOT);

    const statuses: string[] = [];
    store.subscribe(() => statuses.push(store.snapshot(resource.key).status));
    const pending = store.load(resource);
    expect(store.snapshot(resource.key).status).toBe('ready');
    await pending;

    expect(statuses).not.toContain('loading');
    expect(store.snapshot(resource.key).contentRevision).toBe(contentRevision);
    expect(store.editorScrollTop(resource.key)).toBe(480);
  });

  it('flushes a deactivated file without releasing its content, history, or grant', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce(externalSnapshot());
    await store.load(externalResource);
    store.persistEditorState(externalResource.key, { history: ['typed'] });
    store.updateText(externalResource.key, 'latest outside');

    await expect(store.flush(externalResource.key)).resolves.toBe(true);
    expect(store.snapshot(externalResource.key).status).toBe('ready');
    expect(store.editorState(externalResource.key)).toEqual({ history: ['typed'] });
    expect(api.releaseExternalFileAccess).not.toHaveBeenCalled();

    await expect(store.close(externalResource.key)).resolves.toBe(true);
    expect(api.releaseExternalFileAccess).toHaveBeenCalledWith('grant-1');
    expect(store.snapshot(externalResource.key).status).toBe('idle');
  });

  it('reauthorizes without reloading or discarding the latest in-memory edit', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce(externalSnapshot());
    await store.load(externalResource);
    store.updateText(externalResource.key, 'unsaved latest');
    api.writeFileResource.mockClear();

    await expect(store.reauthorize(externalResource.key, externalGrant('grant-2'))).resolves.toBe(true);

    expect(api.readFileResource).toHaveBeenCalledTimes(1);
    expect(api.writeFileResource).toHaveBeenCalledWith(expect.objectContaining({
      content: 'unsaved latest',
      externalAccessToken: 'grant-2',
    }));
    expect(store.snapshot(externalResource.key).snapshot?.kind === 'text'
      && store.snapshot(externalResource.key).snapshot.content).toBe('unsaved latest');
  });

  it('releases a primed external grant even when the Tab closes before loading', async () => {
    const store = createStore();
    store.primeExternalGrant(
      externalResource.key,
      externalResource.projectId,
      externalResource.locator.canonicalPath,
      externalGrant('primed-only'),
    );

    await expect(store.close(externalResource.key)).resolves.toBe(true);
    expect(api.releaseExternalFileAccess).toHaveBeenCalledWith('primed-only');
  });

  it('renews an external grant before expiry and releases the rotated token', async () => {
    const store = createStore();
    const expiring = {
      ...externalGrant('grant-expiring'),
      expiresAtMs: String(Date.now() + 61_000),
    };
    api.readFileResource.mockResolvedValueOnce(externalSnapshot('outside', expiring));
    api.renewExternalFileAccess.mockResolvedValueOnce(externalGrant('grant-rotated'));
    await store.load(externalResource);

    await vi.advanceTimersByTimeAsync(1_000);
    expect(api.renewExternalFileAccess).toHaveBeenCalledWith('grant-expiring');
    expect(store.snapshot(externalResource.key).snapshot?.externalAccessGrant?.token).toBe('grant-rotated');

    await store.close(externalResource.key);
    expect(api.releaseExternalFileAccess).toHaveBeenCalledWith('grant-rotated');
  });

  it('reloads a clean file change and turns a pending edit into a conflict', async () => {
    const store = createStore();
    let onChange: ((event: WorkspaceFileChangedEventVm) => void) | null = null;
    api.subscribeWorkspaceFileChanges.mockImplementationOnce(async (listener) => {
      onChange = listener;
      return () => {};
    });
    await store.load(resource);
    await store.startRootWatch(MAIN_ROOT);
    api.readFileResource.mockResolvedValueOnce(snapshot('external clean', revision('disk-2')));
    onChange?.({
      projectId: resource.projectId,
      workspacePath: null,
      canonicalPath: resource.locator.canonicalPath,
      kind: 'modified',
      revision: revision('disk-2'),
      operationId: null,
    });
    await vi.waitFor(() => expect(store.snapshot(resource.key).snapshot?.kind === 'text'
      && store.snapshot(resource.key).snapshot.content).toBe('external clean'));

    store.updateText(resource.key, 'pending local');
    onChange?.({
      projectId: resource.projectId,
      workspacePath: null,
      canonicalPath: resource.locator.canonicalPath,
      kind: 'modified',
      revision: revision('disk-3'),
      operationId: null,
    });
    expect(store.snapshot(resource.key).saveState.kind).toBe('conflict');

    onChange?.({
      projectId: resource.projectId,
      workspacePath: null,
      canonicalPath: resource.locator.canonicalPath,
      kind: 'removed',
      revision: null,
      operationId: null,
    });
    expect(store.snapshot(resource.key).status).toBe('ready');
    expect(store.snapshot(resource.key).snapshot?.kind === 'text'
      && store.snapshot(resource.key).snapshot.content).toBe('pending local');
    expect(store.snapshot(resource.key).saveState).toMatchObject({
      kind: 'error',
      errorCode: 'workspace-file.not-found',
    });
  });

  it('rereads a cached file after the project watch stops and keeps it while that watch stays active', async () => {
    const store = createStore();
    const other: FileWorkspaceResource = {
      ...resource,
      key: 'file:project-1:D:/repo/other.txt',
      title: 'other.txt',
      locator: { ...resource.locator, canonicalPath: 'D:/repo/other.txt', relativePath: 'other.txt' },
    };
    await store.load(resource);
    await store.load(other);
    await store.startRootWatch(MAIN_ROOT);
    await store.load(resource);
    expect(api.readFileResource).toHaveBeenCalledTimes(2);

    await store.stopRootWatch(MAIN_ROOT);
    api.readFileResource.mockResolvedValueOnce(snapshot('after gap', revision('disk-2')));
    await store.load(resource);

    expect(store.snapshot(resource.key).snapshot?.kind === 'text' && store.snapshot(resource.key).snapshot.content).toBe('after gap');
    expect(api.readFileResource).toHaveBeenCalledTimes(3);
    expect(store.snapshot(other.key).snapshot?.kind === 'text' && store.snapshot(other.key).snapshot.content).toBe('start');
  });

  it('reconciles clean cached content after the workspace watcher becomes active', async () => {
    const store = createStore();
    await store.load(resource);
    api.readFileResource.mockResolvedValueOnce(snapshot('changed while inactive', revision('disk-2')));

    const reconciliation = store.reconcile(resource.key);

    expect(store.snapshot(resource.key).status).toBe('ready');
    await reconciliation;
    expect(store.snapshot(resource.key).snapshot?.kind === 'text'
      && store.snapshot(resource.key).snapshot.content).toBe('changed while inactive');
    expect(api.readFileResource).toHaveBeenCalledTimes(2);
  });

  it('rolls back a failed watcher activation so the next activation can retry', async () => {
    const store = createStore();
    api.startWorkspaceFileWatch
      .mockRejectedValueOnce({ code: 'workspace-file.watch-failed' })
      .mockResolvedValueOnce(undefined);

    await expect(store.startRootWatch(MAIN_ROOT)).rejects.toMatchObject({
      code: 'workspace-file.watch-failed',
    });
    await store.startRootWatch(MAIN_ROOT);
    await store.stopRootWatch(MAIN_ROOT);

    expect(api.startWorkspaceFileWatch).toHaveBeenCalledTimes(2);
    expect(api.stopWorkspaceFileWatch).toHaveBeenCalledTimes(1);
  });

  it('reconciles clean cached content after a watcher scope invalidation', async () => {
    const store = createStore();
    let onChange: ((event: WorkspaceFileChangedEventVm) => void) | null = null;
    api.subscribeWorkspaceFileChanges.mockImplementationOnce(async (listener) => {
      onChange = listener;
      return () => {};
    });
    await store.load(resource);
    await store.startRootWatch(MAIN_ROOT);
    api.readFileResource.mockResolvedValueOnce(snapshot('recovered after overflow', revision('disk-2')));

    onChange?.({
      projectId: resource.projectId,
      workspacePath: null,
      canonicalPath: 'D:/repo',
      kind: 'invalidated',
      revision: null,
      operationId: null,
    });

    await vi.waitFor(() => expect(store.snapshot(resource.key).snapshot?.kind === 'text'
      && store.snapshot(resource.key).snapshot.content).toBe('recovered after overflow'));
  });
});

describe('FileContentStore file roots', () => {
  it('keeps one backend watch per root and reads a file in its own root', async () => {
    const store = createStore();
    await store.startRootWatch(MAIN_ROOT);
    await store.startRootWatch(WORKTREE_ROOT);
    await store.startRootWatch(WORKTREE_ROOT);
    expect(api.startWorkspaceFileWatch).toHaveBeenCalledTimes(2);
    expect(api.startWorkspaceFileWatch).toHaveBeenCalledWith(WORKTREE_ROOT);

    await store.stopRootWatch(WORKTREE_ROOT);
    expect(api.stopWorkspaceFileWatch).not.toHaveBeenCalled();
    await store.stopRootWatch(WORKTREE_ROOT);
    expect(api.stopWorkspaceFileWatch).toHaveBeenCalledWith(WORKTREE_ROOT);
    await store.stopRootWatch(MAIN_ROOT);

    await store.load({ ...resource, workspacePath: WORKTREE_ROOT.workspacePath });
    expect(api.readFileResource).toHaveBeenLastCalledWith(WORKTREE_ROOT, resource.locator.canonicalPath, undefined, false);
  });

  it('reconciles only files of the root whose watch was invalidated', async () => {
    const store = createStore();
    let onChange: ((event: WorkspaceFileChangedEventVm) => void) | null = null;
    api.subscribeWorkspaceFileChanges.mockImplementationOnce(async (listener) => {
      onChange = listener;
      return () => {};
    });
    await store.load(resource);
    await store.startRootWatch(MAIN_ROOT);
    expect(api.readFileResource).toHaveBeenCalledTimes(1);

    onChange?.({ ...WORKTREE_ROOT, canonicalPath: 'D:/repo/.wt/a', kind: 'invalidated', revision: null, operationId: null });
    await Promise.resolve();
    expect(api.readFileResource).toHaveBeenCalledTimes(1);

    api.readFileResource.mockResolvedValueOnce(snapshot('main invalidated', revision('disk-2')));
    onChange?.({ ...MAIN_ROOT, canonicalPath: 'D:/repo', kind: 'invalidated', revision: null, operationId: null });
    await vi.waitFor(() => expect(store.snapshot(resource.key).snapshot?.kind === 'text'
      && store.snapshot(resource.key).snapshot.content).toBe('main invalidated'));
  });
});

describe('FileContentStore Markdown runtime contract', () => {
  const markdownResource: FileWorkspaceResource = {
    ...resource,
    key: 'file:project-1:D:/repo/readme.md',
    title: 'readme.md',
    locator: { ...resource.locator, canonicalPath: 'D:/repo/readme.md', relativePath: 'readme.md' },
  };

  it('keeps Markdown mode in the file runtime and rejects live preview above the configured threshold', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce({ ...snapshot('# Title'), locator: markdownResource.locator, language: 'markdown' });
    await store.load(markdownResource);

    expect(store.markdownMode(markdownResource.key)).toBe('live-preview');
    store.setMarkdownMode(markdownResource.key, 'source');
    expect(store.markdownMode(markdownResource.key)).toBe('source');

    store.configure({ ...FALLBACK_WORKSPACE_FILES, markdownLivePreviewMaxChars: 3 });
    store.setMarkdownMode(markdownResource.key, 'live-preview');
    expect(store.markdownMode(markdownResource.key)).toBe('source');
  });

  it('resolves embedded images through preview tokens and releases them when the reference disappears', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce({ ...snapshot('![diagram](image.png)'), locator: markdownResource.locator, language: 'markdown' });
    await store.load(markdownResource);
    await store.syncMarkdownImages(markdownResource.key, ['image.png']);

    expect(api.resolveMarkdownImage).toHaveBeenCalledWith(expect.objectContaining({
      source: {
        kind: 'document',
        canonicalPath: 'D:/repo/readme.md',
        externalAccessToken: null,
        approvedExternalTargets: [],
      },
      rawSrc: 'image.png',
    }));
    expect(store.markdownImages(markdownResource.key).get('image.png')?.kind).toBe('ready');

    await store.syncMarkdownImages(markdownResource.key, []);
    expect(api.releaseWorkspaceFilePreview).toHaveBeenCalledWith('preview-1');
    expect(store.markdownImages(markdownResource.key).size).toBe(0);
  });

  it('confirms all currently referenced directory-external images once and retries exact targets', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce({ ...snapshot('![outside](../outside.png)'), locator: markdownResource.locator, language: 'markdown' });
    api.resolveMarkdownImage
      .mockResolvedValueOnce({ kind: 'approvalRequired', canonicalPath: 'D:/outside.png', reason: 'outside-document-directory' })
      .mockResolvedValueOnce({
        kind: 'ready', canonicalPath: 'D:/outside.png', previewGrant: previewGrant('preview-outside'),
        mimeType: 'image/png', width: 100, height: 80, animated: false,
      });
    await store.load(markdownResource);
    await store.syncMarkdownImages(markdownResource.key, ['../outside.png']);
    expect(store.markdownImages(markdownResource.key).get('../outside.png')?.kind).toBe('approvalRequired');

    await store.approveMarkdownImages(markdownResource.key);
    expect(api.resolveMarkdownImage.mock.calls[1]?.[0].source.approvedExternalTargets).toEqual(['D:/outside.png']);
    expect(store.markdownImages(markdownResource.key).get('../outside.png')?.kind).toBe('ready');
  });

  it('renews Markdown preview grants before expiry and releases the old token after replacement', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce({ ...snapshot('![diagram](image.png)'), locator: markdownResource.locator, language: 'markdown' });
    api.resolveMarkdownImage
      .mockResolvedValueOnce({
        kind: 'ready', canonicalPath: 'D:/repo/image.png', previewGrant: previewGrant('preview-old'),
        mimeType: 'image/png', width: 640, height: 360, animated: false,
      })
      .mockResolvedValueOnce({
        kind: 'ready', canonicalPath: 'D:/repo/image.png', previewGrant: previewGrant('preview-new'),
        mimeType: 'image/png', width: 640, height: 360, animated: false,
      });

    await store.load(markdownResource);
    await store.syncMarkdownImages(markdownResource.key, ['image.png']);
    await vi.advanceTimersByTimeAsync(4 * 60 * 1_000);

    const image = store.markdownImages(markdownResource.key).get('image.png');
    expect(image?.kind === 'ready' && image.previewGrant.token).toBe('preview-new');
    expect(api.releaseWorkspaceFilePreview).toHaveBeenCalledWith('preview-old');
  });

  it('keeps the current Markdown preview grant when renewal fails and retries later', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce({ ...snapshot('![diagram](image.png)'), locator: markdownResource.locator, language: 'markdown' });
    api.resolveMarkdownImage
      .mockResolvedValueOnce({
        kind: 'ready', canonicalPath: 'D:/repo/image.png', previewGrant: previewGrant('preview-current'),
        mimeType: 'image/png', width: 640, height: 360, animated: false,
      })
      .mockRejectedValueOnce({ code: 'workspace-file.runtime-unavailable' })
      .mockResolvedValueOnce({
        kind: 'ready', canonicalPath: 'D:/repo/image.png', previewGrant: previewGrant('preview-recovered'),
        mimeType: 'image/png', width: 640, height: 360, animated: false,
      });

    await store.load(markdownResource);
    await store.syncMarkdownImages(markdownResource.key, ['image.png']);
    await vi.advanceTimersByTimeAsync(4 * 60 * 1_000);
    let image = store.markdownImages(markdownResource.key).get('image.png');
    expect(image?.kind === 'ready' && image.previewGrant.token).toBe('preview-current');

    await vi.advanceTimersByTimeAsync(15_000);
    image = store.markdownImages(markdownResource.key).get('image.png');
    expect(image?.kind === 'ready' && image.previewGrant.token).toBe('preview-recovered');
  });

  it('does not send remote Markdown image URLs to the local preview resolver', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce({ ...snapshot('![remote](https://example.com/a.png)'), locator: markdownResource.locator, language: 'markdown' });
    await store.load(markdownResource);
    await store.syncMarkdownImages(markdownResource.key, ['https://example.com/a.png']);

    expect(api.resolveMarkdownImage).not.toHaveBeenCalled();
    expect(store.markdownImages(markdownResource.key).size).toBe(0);
  });

  it('reissues the active grant after an image load error but ignores stale widget errors', async () => {
    const store = createStore();
    api.readFileResource.mockResolvedValueOnce({ ...snapshot('![diagram](image.png)'), locator: markdownResource.locator, language: 'markdown' });
    api.resolveMarkdownImage
      .mockResolvedValueOnce({
        kind: 'ready', canonicalPath: 'D:/repo/image.png', previewGrant: previewGrant('preview-broken'),
        mimeType: 'image/png', width: 640, height: 360, animated: false,
      })
      .mockResolvedValueOnce({
        kind: 'ready', canonicalPath: 'D:/repo/image.png', previewGrant: previewGrant('preview-reissued'),
        mimeType: 'image/png', width: 640, height: 360, animated: false,
      });

    await store.load(markdownResource);
    await store.syncMarkdownImages(markdownResource.key, ['image.png']);
    await store.refreshMarkdownImages(markdownResource.key, 'already-replaced');
    expect(api.resolveMarkdownImage).toHaveBeenCalledTimes(1);

    await store.refreshMarkdownImages(markdownResource.key, 'preview-broken');
    const image = store.markdownImages(markdownResource.key).get('image.png');
    expect(image?.kind === 'ready' && image.previewGrant.token).toBe('preview-reissued');
  });
});
