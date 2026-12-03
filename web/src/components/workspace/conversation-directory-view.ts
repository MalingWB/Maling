import { BoundedLruCache } from '@/lib/bounded-lru-cache';
import type { WorkspaceDirectoryEntryVm } from '@/types';
import { CONVERSATION_WORKSPACE_LRU_LIMIT } from './right-workspace-context';

export interface ConversationDirectoryView {
  expanded: string[];
  selected: WorkspaceDirectoryEntryVm | null;
}

const views = new BoundedLruCache<string, ConversationDirectoryView>(CONVERSATION_WORKSPACE_LRU_LIMIT);

export function conversationDirectoryView(key: string) {
  return views.get(key) ?? { expanded: [], selected: null };
}

export function rememberDirectoryView(key: string, view: ConversationDirectoryView) {
  views.set(key, view);
}

export function directoryFileIdentity(entry: WorkspaceDirectoryEntryVm): WorkspaceDirectoryEntryVm {
  const { name, relativePath, canonicalPath, kind, hasChildren, byteLength, modifiedAtNs } = entry;
  return { name, relativePath, canonicalPath, kind, hasChildren, byteLength, modifiedAtNs };
}
