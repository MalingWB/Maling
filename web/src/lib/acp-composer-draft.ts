import { conversationRunIdentityKey, type ConversationRunIdentityLocator } from './conversation-run-identity';
import { useCallback, useReducer, useRef, type Dispatch, type SetStateAction } from 'react';
import {
  attachmentItemsFromPaths,
  revokeAttachmentPreviewUrls,
  type AttachmentItem,
} from './attachment-service';
import type { ComposerQuote, ComposerWorkspaceFileRef } from './composer-context';
import type { AttachmentFileRef } from '@/api/client';
import type { ConversationQueuedPromptDraftVm, RightWorkspaceFileTargetVm, UserPromptRole } from '@/types';
import i18n from '@/i18n';
import { fileReferenceIdentity, fileReferenceLabel, fileReferenceProjectId } from './file-reference-source';
import { createUserPromptSubmission } from './composer-context';

export interface AcpComposerDraft {
  content: string;
  role?: UserPromptRole | null;
  /** The previous send consumed the message, not its role selection. */
  roleCarried?: boolean;
  attachments: AttachmentItem[];
  quotes: ComposerQuote[];
  workspaceFiles: ComposerWorkspaceFileRef[];
}

export function queuedPromptToAcpComposerDraft(
  item: ConversationQueuedPromptDraftVm,
  fileRefs: readonly AttachmentFileRef[] = [],
  targets: readonly RightWorkspaceFileTargetVm[] = [],
  unresolvedAttachmentPaths: readonly string[] = [],
  unresolvedSourceIds: readonly string[] = [],
): AcpComposerDraft {
  const metadata = new Map(targets.map(target => [fileReferenceIdentity(target.source), target]));
  const unresolvedAttachments = new Set(unresolvedAttachmentPaths);
  const unresolvedSources = new Set(unresolvedSourceIds);
  return {
    content: item.content,
    role: item.role ?? null,
    attachments: attachmentItemsFromPaths(item.attachmentPaths, fileRefs).map((attachment, index) => (
      unresolvedAttachments.has(item.attachmentPaths[index])
        ? { ...attachment, unavailable: true }
        : attachment
    )),
    quotes: item.quotes.map(({ id, text, source }) => ({ id, text, source })),
    workspaceFiles: (item.workspaceFiles ?? []).map((source) => {
      const id = fileReferenceIdentity(source);
      const target = metadata.get(id);
      const unavailable = unresolvedSources.has(id) || target?.availability.kind === 'unavailable';
      const label = fileReferenceLabel(source);
      return {
        id, source, projectId: fileReferenceProjectId(source),
        relativePath: target?.relativePath ?? label,
        name: target?.name || label.split(/[\\/]/).at(-1) || i18n.t('workspace.filesPanel.file'),
        byteLength: target?.byteLength ?? null,
        mimeType: target?.mimeType ?? 'application/octet-stream',
        ...(target?.absolutePath ? { canonicalPath: target.absolutePath } : {}),
        ...(unavailable ? { unavailable: true } : {}),
      };
    }),
  };
}

export const MAX_ACP_COMPOSER_DRAFTS = 64;
export const MAX_ACP_COMPOSER_DRAFT_ATTACHMENT_BYTES = 100 * 1024 * 1024;

export function acpComposerDraftToPromptSubmission(
  draft: AcpComposerDraft,
  inheritedRole?: UserPromptRole | null,
) {
  return createUserPromptSubmission(
    draft.content,
    draft.quotes,
    draft.role !== undefined ? draft.role : inheritedRole,
    draft.workspaceFiles,
  );
}

function emptyDraft(): AcpComposerDraft {
  return { content: '', attachments: [], quotes: [], workspaceFiles: [] };
}

export function hasDraftContent(draft: AcpComposerDraft) {
  return draft.content.length > 0
    || (draft.role != null && !draft.roleCarried)
    || draft.attachments.length > 0
    || draft.quotes.length > 0
    || draft.workspaceFiles.length > 0;
}

function attachmentBytes(draft: AcpComposerDraft) {
  return draft.attachments.reduce((total, attachment) => total + attachment.size, 0);
}

/** Process-lifetime canonical store for unsubmitted ACP follow-up drafts. */
export class AcpComposerDraftStore {
  private readonly entries = new Map<string, AcpComposerDraft>();

  constructor(
    private readonly maxDrafts = MAX_ACP_COMPOSER_DRAFTS,
    private readonly maxAttachmentBytes = MAX_ACP_COMPOSER_DRAFT_ATTACHMENT_BYTES,
  ) {}

  get size() {
    return this.entries.size;
  }

  read(key: string, initialRunKey?: string | null): AcpComposerDraft {
    // A freshly created Direct run may not have its first attempt yet. Move
    // the draft once when its root composer acquires an attempt identity.
    if (initialRunKey && !this.entries.has(key)) {
      const initial = this.entries.get(initialRunKey);
      if (initial) {
        this.entries.delete(initialRunKey);
        this.entries.set(key, initial);
      }
    }
    const draft = this.entries.get(key);
    if (!draft) return emptyDraft();
    this.entries.delete(key);
    this.entries.set(key, draft);
    return draft;
  }

  write(key: string, draft: AcpComposerDraft) {
    this.entries.delete(key);
    // An explicit removal suppresses inheritance across navigation, but can be replaced.
    if (hasDraftContent(draft) || draft.role !== undefined) this.entries.set(key, draft);
    this.evictOverflow(key);
  }

  restoreIfEmpty(key: string, draft: AcpComposerDraft) {
    if (hasDraftContent(this.entries.get(key) ?? emptyDraft())) return false;
    this.write(key, draft);
    return true;
  }

  replaceIfUnchanged(key: string, expected: AcpComposerDraft, next: AcpComposerDraft) {
    if ((this.entries.get(key) ?? null) !== expected) return false;
    this.write(key, next);
    return true;
  }

  dispose() {
    for (const draft of this.entries.values()) revokeAttachmentPreviewUrls(draft.attachments);
    this.entries.clear();
  }

  private evictOverflow(activeKey: string) {
    let totalBytes = [...this.entries.values()].reduce(
      (total, draft) => total + attachmentBytes(draft),
      0,
    );
    while (this.entries.size > this.maxDrafts || totalBytes > this.maxAttachmentBytes) {
      const oldestKey = this.entries.keys().next().value as string | undefined;
      if (oldestKey === undefined) break;
      if (oldestKey === activeKey && this.entries.size === 1) break;
      const oldest = this.entries.get(oldestKey);
      this.entries.delete(oldestKey);
      if (oldest) {
        totalBytes -= attachmentBytes(oldest);
        revokeAttachmentPreviewUrls(oldest.attachments);
      }
    }
  }
}

const acpComposerDraftStore = new AcpComposerDraftStore();

export function deferInitialCommandQuotes(run: ConversationRunIdentityLocator, quotes: ComposerQuote[]) {
  const key = conversationRunIdentityKey(run);
  if (key && quotes.length) acpComposerDraftStore.restoreIfEmpty(key, { ...emptyDraft(), quotes });
}

export function disposeAcpComposerDrafts() {
  acpComposerDraftStore.dispose();
}

export interface AcpComposerDraftController {
  draft: AcpComposerDraft;
  setRole: (role: UserPromptRole | null) => void;
  setContent: Dispatch<SetStateAction<string>>;
  setAttachments: Dispatch<SetStateAction<AttachmentItem[]>>;
  setQuotes: Dispatch<SetStateAction<ComposerQuote[]>>;
  setWorkspaceFiles: Dispatch<SetStateAction<ComposerWorkspaceFileRef[]>>;
  clearIfUnchanged: (expected: AcpComposerDraft, carryRole?: boolean) => boolean;
  restoreIfEmpty: (draft: AcpComposerDraft) => boolean;
  replaceIfUnchanged: (expected: AcpComposerDraft, next: AcpComposerDraft) => boolean;
}

export function useAcpComposerDraft(key: string, run?: ConversationRunIdentityLocator): AcpComposerDraftController {
  const keyRef = useRef(key);
  const draftRef = useRef<AcpComposerDraft | null>(null);
  if (!draftRef.current) draftRef.current = acpComposerDraftStore.read(key, run && conversationRunIdentityKey(run));
  const [, renderCurrentDraft] = useReducer((revision: number) => revision + 1, 0);
  if (keyRef.current !== key) {
    keyRef.current = key;
    draftRef.current = acpComposerDraftStore.read(key, run && conversationRunIdentityKey(run));
  }

  const setRole = useCallback((role: UserPromptRole | null) => {
    const current = draftRef.current ?? emptyDraft();
    const updated = { ...current, role, roleCarried: false };
    draftRef.current = updated;
    acpComposerDraftStore.write(key, updated);
    renderCurrentDraft();
  }, [key]);
  const setContent = useCallback<Dispatch<SetStateAction<string>>>((next) => {
    const current = draftRef.current ?? emptyDraft();
    const content = typeof next === 'function' ? next(current.content) : next;
    if (content === current.content) return;
    const updated = { ...current, content };
    draftRef.current = updated;
    acpComposerDraftStore.write(key, updated);
    renderCurrentDraft();
  }, [key]);

  const setAttachments = useCallback<Dispatch<SetStateAction<AttachmentItem[]>>>((next) => {
    const current = draftRef.current ?? emptyDraft();
    const attachments = typeof next === 'function' ? next(current.attachments) : next;
    if (attachments === current.attachments) return;
    const updated = { ...current, attachments };
    draftRef.current = updated;
    acpComposerDraftStore.write(key, updated);
    renderCurrentDraft();
  }, [key]);

  const setQuotes = useCallback<Dispatch<SetStateAction<ComposerQuote[]>>>((next) => {
    const current = draftRef.current ?? emptyDraft();
    const quotes = typeof next === 'function' ? next(current.quotes) : next;
    if (quotes === current.quotes) return;
    const updated = { ...current, quotes };
    draftRef.current = updated;
    acpComposerDraftStore.write(key, updated);
    renderCurrentDraft();
  }, [key]);

  const setWorkspaceFiles = useCallback<Dispatch<SetStateAction<ComposerWorkspaceFileRef[]>>>((next) => {
    const current = draftRef.current ?? emptyDraft();
    const workspaceFiles = typeof next === 'function' ? next(current.workspaceFiles) : next;
    if (workspaceFiles === current.workspaceFiles) return;
    const updated = { ...current, workspaceFiles };
    draftRef.current = updated;
    acpComposerDraftStore.write(key, updated);
    renderCurrentDraft();
  }, [key]);

  const clearIfUnchanged = useCallback((expected: AcpComposerDraft, carryRole = false) => {
    if (draftRef.current !== expected) return false;
    const cleared = emptyDraft();
    if (carryRole && expected.role !== undefined) {
      cleared.role = expected.role;
      cleared.roleCarried = true;
    }
    draftRef.current = cleared;
    acpComposerDraftStore.write(key, cleared);
    renderCurrentDraft();
    return true;
  }, [key]);

  const restoreIfEmpty = useCallback((draft: AcpComposerDraft) => {
    if (!acpComposerDraftStore.restoreIfEmpty(key, draft)) return false;
    if (keyRef.current === key) {
      draftRef.current = draft;
      renderCurrentDraft();
    }
    return true;
  }, [key]);

  const replaceIfUnchanged = useCallback((expected: AcpComposerDraft, next: AcpComposerDraft) => {
    if (draftRef.current !== expected) return false;
    if (!acpComposerDraftStore.replaceIfUnchanged(key, expected, next)) return false;
    draftRef.current = next;
    renderCurrentDraft();
    return true;
  }, [key]);

  return {
    draft: draftRef.current ?? emptyDraft(),
    setRole,
    setContent,
    setAttachments,
    setQuotes,
    setWorkspaceFiles,
    clearIfUnchanged,
    restoreIfEmpty,
    replaceIfUnchanged,
  };
}
