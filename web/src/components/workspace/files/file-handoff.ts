import type { EditorSelection } from '@codemirror/state';
import { resolveWorkspaceFileLink } from '@/api';
import { workspaceRootRef } from '@/lib/workspace-root';
import type { FileWorkspaceResource, RightWorkspaceResource } from '../right-workspace-context';
import type { EditorViewportAnchor } from './WorkspaceFileEditor';
import { fileContentStore, type MarkdownEditorMode } from './file-content-store';

type Selection = ReturnType<EditorSelection['toJSON']>;

interface ReadingPosition {
  selection: Selection | null;
  viewport: EditorViewportAnchor | null;
  scrollTop: number;
}

export interface WorkspaceFileHandoff extends ReadingPosition {
  resource: FileWorkspaceResource;
  contentHash: string | null;
  consumedTarget: number;
  markdownMode: MarkdownEditorMode;
  preferSource: boolean;
}

// Only mounted file editors register a reader. Capture on transfer, never on each keystroke.
const activeReaders = new Map<string, () => ReadingPosition>();

export function registerFileHandoffReader(key: string, reader: () => ReadingPosition) {
  activeReaders.set(key, reader);
  return () => {
    if (activeReaders.get(key) === reader) activeReaders.delete(key);
  };
}

async function flushHandoffFile(store: typeof fileContentStore, key: string) {
  if (await store.flush(key)) return;
  const failure = store.snapshot(key).saveState;
  throw { code: failure.kind === 'error' ? failure.errorCode : 'workspace-file.changed-on-disk' };
}

export async function prepareWorkspaceFileHandoff(resource: RightWorkspaceResource, store = fileContentStore): Promise<WorkspaceFileHandoff | null> {
  const file = resource.kind === 'file' ? resource : resource.kind === 'file-browser' ? resource.selectedFile : null;
  if (!file) return null;
  await flushHandoffFile(store, file.key);
  const entry = store.snapshot(file.key);
  const stored = store.editorState(file.key) as { selection?: Selection } | null;
  const position = activeReaders.get(file.key)?.() ?? {
    selection: stored?.selection ?? null,
    viewport: store.editorViewport(file.key),
    scrollTop: store.editorScrollTop(file.key),
  };
  return {
    resource: file,
    ...position,
    contentHash: entry.snapshot?.revision.contentHash ?? null,
    consumedTarget: store.consumedLocationTarget(file.key),
    markdownMode: store.markdownMode(file.key),
    preferSource: entry.snapshot?.kind === 'text' && file.locator.canonicalPath.toLowerCase().endsWith('.svg'),
  };
}

export async function acceptWorkspaceFileHandoff(handoff: WorkspaceFileHandoff | null, store = fileContentStore, signal?: AbortSignal) {
  if (!handoff) return;
  signal?.throwIfAborted();
  const { resource } = handoff;
  await flushHandoffFile(store, resource.key);
  signal?.throwIfAborted();
  // External grants rotate on renewal. Each host resolves its own grant instead of sharing a token.
  if (resource.locator.scope === 'external') {
    const root = workspaceRootRef(resource.projectId, resource.workspacePath);
    const { externalAccessGrant } = await resolveWorkspaceFileLink(root, resource.locator.canonicalPath);
    signal?.throwIfAborted();
    if (!externalAccessGrant) throw { code: 'workspace-file.external-access-denied' };
    if (!await store.reauthorize(resource.key, externalAccessGrant)) {
      store.primeExternalGrant(resource.key, resource.projectId, resource.locator.canonicalPath, externalAccessGrant);
    }
  }
  const entry = await store.load(resource, handoff.preferSource, true);
  signal?.throwIfAborted();
  if (!entry?.snapshot || entry.status !== 'ready') throw { code: entry?.errorCode ?? 'workspace-file.read-failed' };
  if (entry.snapshot.kind !== 'text' || entry.snapshot.revision.contentHash !== handoff.contentHash) return;
  const state = handoff.selection
    ? { doc: entry.snapshot.content.replace(/\r\n?/gu, '\n'), selection: handoff.selection }
    : null;
  store.persistEditorState(resource.key, state, entry.contentRevision, handoff.viewport, handoff.scrollTop);
  store.consumeLocationTarget(resource.key, handoff.consumedTarget);
  store.setMarkdownMode(resource.key, handoff.markdownMode);
}
