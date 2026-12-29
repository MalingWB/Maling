import { createContext, useCallback, useContext, useLayoutEffect, useEffect, useMemo, useReducer, useRef, useState, type ReactNode } from 'react';
import { workspaceWindowOwner, focusWorkspaceWindow } from '@/lib/workspace-detached';
import { BoundedLruCache } from '@/lib/bounded-lru-cache';
import { mermaidSourceDigest } from '@/lib/mermaid-diagram';
import { revokeAttachmentPreviewUrls, type AttachmentItem } from '@/lib/attachment-service';
import {
  WorkspaceFileReferenceBridgeProvider,
  useWorkspaceFileReferenceBridgeState,
} from './workspace-file-reference-bridge';
import { RIGHT_WORKSPACE_DEFAULT_WIDTH } from './workspace-layout';
import {
  MAIN_WORKSPACE_TAB_ROOT,
  effectiveWorkspaceTabRoot,
  normalizeWorkspacePath,
  sameWorkspacePath,
  sameWorkspaceTabRoot,
  workspaceRootRef,
  workspaceTabRootForLocation,
  type WorkspaceTabRoot,
} from '@/lib/workspace-root';
import type { AcpAttemptWorkspaceLocator, RemoteQueueLocator, SessionWorkLocationVm, WorkspaceRootRef } from '@/types';
export type { AcpAttemptWorkspaceLocator } from '@/types';

export type AgentTranscriptLocator = AcpAttemptWorkspaceLocator;

export interface ConversationRunLocator {
  projectId: string;
  taskId: string;
  taskUuid?: string | null;
  runId: string;
}

export interface HiddenPromptSectionWorkspaceLocator extends AcpAttemptWorkspaceLocator {
  eventId: string;
  eventSeq: number;
  partIndex: number;
}

export type ConversationWorkspaceScope =
  | { kind: 'draft'; key: string; projectId: string }
  | { kind: 'conversation'; key: string; projectId: string; taskId: string; taskUuid?: string | null; runId: string };

interface RightWorkspaceResourceBase {
  key: string;
  scopeKey: string;
  title: string;
  description?: string | null;
  attention: boolean;
  /** Pinned tabs survive "关闭其他 / 关闭右侧 / 全部关闭"; the user unpins explicitly. */
  pinned?: boolean;
}

/**
 * Tabs whose content lives under the session's work location. `root` is a
 * projection of the current session; `browseMain` records the user's choice
 * to view the project root while the session's worktree is unavailable.
 */
interface WorkspaceRootedResource {
  projectId: string;
  root: WorkspaceTabRoot;
  browseMain: boolean;
}

export type FileBrowserWorkspaceResource = RightWorkspaceResourceBase & WorkspaceRootedResource & {
  kind: 'file-browser';
  selectedFile?: FileWorkspaceResource | null;
};

export type ConversationDirectoryWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'conversation-directory';
  locator: ConversationRunLocator & { roundId: string; nodeId: string; attemptId: string; outerNodeId?: string | null; outerAttemptId?: string | null };
};

export type ConversationDirectoryWorkspaceEntry = Omit<ConversationDirectoryWorkspaceResource, 'key'>;

export type AgentTranscriptResource = RightWorkspaceResourceBase & {
  kind: 'agent-transcript';
  status: string;
  locator: AgentTranscriptLocator;
};

export type FileWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'file';
  projectId: string;
  /** Root the file was resolved in; `null` is the project root. */
  workspacePath: string | null;
  /** Explicit file provenance is independent of the receiving session's directory. */
  source?: Extract<import('@/types').PromptWorkspaceFileRef, { kind: 'git-file' | 'turn-file' | 'turn-attachment' }>;
  locator: import('@/types').WorkspaceFileLocatorVm;
  target: import('@/types').FileTargetLocationVm | null;
  targetRevision: number;
};

export type TurnFileWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'file-diff' | 'file-version';
  locator: import('@/types').TurnFileLocatorVm;
  changeSetId: string;
  changeId: string;
};

export type GitFileComparisonWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'file-diff';
  projectId: string;
  gitSource: import('@/types').GitComparisonSourceVm;
  reviewSessionId?: string | null;
  reviewItemId?: string | null;
  reviewLanding?: 'top' | 'first-change' | 'last-change' | null;
};

export type TurnAttachmentWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'turn-attachment';
  locator: import('@/types').TurnFileLocatorVm;
  changeSetId: string;
  attachmentId: string;
};

export type SourceControlWorkspaceResource = RightWorkspaceResourceBase & WorkspaceRootedResource & {
  kind: 'source-control';
};

/** The kinds read from the session's attempt directory. */
export type ConversationAssetKind = 'artifact' | 'message-attachment' | 'input-attachment';

/** A file a remote task's delivery produced, addressed like the delivery draft that lists it. */
export interface RemoteDeliveryFileLocator {
  locator: RemoteQueueLocator;
  revision: number;
  field: string;
}

/** A conversation asset: read from the attempt directory, or the local copy of a delivery file. */
export type ConversationAssetWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'conversation-asset';
  name: string;
  path?: string | null;
} & (
  | { assetKind: ConversationAssetKind; locator: AcpAttemptWorkspaceLocator }
  | { assetKind: 'remote-delivery-file'; delivery: RemoteDeliveryFileLocator }
);

export type DraftAttachmentWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'draft-attachment';
  projectId: string;
  attachment: AttachmentItem;
  /** Message preview key recorded after a successful send. Absent until then. */
  previewAliasKey?: string;
};

export type WorkflowViewWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'workflow-view';
  locator: ConversationRunLocator;
};

export type WorkflowEditWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'workflow-edit';
  mode: 'edit' | 'repair';
  locator: ConversationRunLocator;
};

export type AutoConfigWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'auto-config';
  locator: ConversationRunLocator;
};

export type SystemPromptWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'system-prompt';
  locator: AcpAttemptWorkspaceLocator;
};

export type HiddenPromptSectionWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'hidden-prompt-section';
  locator: HiddenPromptSectionWorkspaceLocator;
};

export type CompactionSummaryWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'compaction-summary';
  locator: AcpAttemptWorkspaceLocator & { eventId: string };
};

export type RawFramesWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'raw-frames';
  locator: AcpAttemptWorkspaceLocator;
};

export type ScheduledTaskConfigWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'scheduled-task-config';
};

/**
 * 工作流铸造预览（方案 §5.2）：Forge 会话的 Spec 只读摘要（第一阶段视图；
 * 第三阶段同 Tab 原位切换为流程图/编辑器预览）。Task 级定位——Spec 是会话
 * 状态，不随 run 变化；重开时从 Spec 存档全量重建。
 */
export type ForgePreviewWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'forge-preview';
  taskUuid: string;
  projectId: string;
  taskId: string;
};

export type BrowserWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'browser';
};

/**
 * A Mermaid diagram from rendered Markdown. Markdown has no locator back to its
 * message, so the bounded diagram source itself is the content-addressed identity.
 */
export type MermaidDiagramWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'mermaid-diagram';
  source: string;
};

export type TerminalWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'terminal';
  selection?: { scopeKey: string | null; sessionId: string | null };
  /** Directory for the next local session ("在此目录打开终端"); cleared once that session exists. */
  initialCwd?: string | null;
};

export type RightWorkspaceResource =
  | AcpImageWorkspaceResource
  | MermaidDiagramWorkspaceResource
  | AgentTranscriptResource
  | FileBrowserWorkspaceResource
  | ConversationDirectoryWorkspaceResource
  | FileWorkspaceResource
  | TurnFileWorkspaceResource
  | TurnAttachmentWorkspaceResource
  | GitFileComparisonWorkspaceResource
  | SourceControlWorkspaceResource
  | ConversationAssetWorkspaceResource
  | DraftAttachmentWorkspaceResource
  | WorkflowViewWorkspaceResource
  | WorkflowEditWorkspaceResource
  | AutoConfigWorkspaceResource
  | SystemPromptWorkspaceResource
  | HiddenPromptSectionWorkspaceResource
  | CompactionSummaryWorkspaceResource
  | RawFramesWorkspaceResource
  | ScheduledTaskConfigWorkspaceResource
  | ForgePreviewWorkspaceResource
  | BrowserWorkspaceResource
  | TerminalWorkspaceResource;

export interface RightWorkspaceSessionState {
  /** Most recent first, local to this conversation. Never used as file identity. */
  previewKeys?: readonly string[];
  /** MRU of open, grouped non-file views in this session only. */
  toolKeys?: readonly string[];
  tabs: RightWorkspaceResource[];
  activeTabKey: string | null;
}

export type AcpImageWorkspaceResource = RightWorkspaceResourceBase & {
  kind: 'acp-image';
  locator: import('@/types').TurnFileLocatorVm;
  image: import('@/types').AcpImageRef;
};

export interface RightWorkspaceShellState {
  requestedOpen: boolean;
  openRevision: number;
  width: number;
}

type RightWorkspacePresentationState = Pick<RightWorkspaceShellState, 'requestedOpen' | 'openRevision'>;

export interface RightWorkspaceState extends RightWorkspaceSessionState, RightWorkspaceShellState {
  scopeKey: string | null;
}

interface RightWorkspaceContextValue extends RightWorkspaceState {
  openResource: (resource: RightWorkspaceResource) => void | Promise<void>;
  openWorkspace: () => void;
  activateTab: (key: string) => void | Promise<void>;
  closeTab: (key: string) => void | Promise<void>;
  closeWorkspace: () => void | Promise<void>;
  setWidth: (width: number) => void;
  renderResource: (resource: RightWorkspaceResource) => ReactNode;
  refreshResourceRenderers: () => void;
  projectId: string | null;
  conversationDirectoryEntry: ConversationDirectoryWorkspaceEntry | null;
  setConversationDirectoryEntry: (entry: ConversationDirectoryWorkspaceEntry | null) => void;
  rememberTerminalSelection: (resource: RightWorkspaceResource, scopeKey: string | null, sessionId: string | null) => void;
  /** Drops a consumed "在此目录打开终端" request from the terminal resource. */
  clearTerminalInitialCwd: (resource: RightWorkspaceResource) => void;
  registerResourceRenderer: (kind: RightWorkspaceResourceKind, renderer: RightWorkspaceResourceRenderer) => () => void;
  registerResourceCloseResolver: (kind: RightWorkspaceResourceKind, resolver: RightWorkspaceResourceCloseResolver) => () => void;
}

export interface RightWorkspaceCommands {
  scopeKey: string | null;
  projectId: string | null;
  openResource: (resource: RightWorkspaceResource) => void | Promise<void>;
  closeTab: (key: string) => void | Promise<void>;
  getResource: (key: string) => RightWorkspaceResource | null;
  /** Non-subscribing snapshot of the open tabs, read at call time (menus compute "关闭右侧" counts on open). */
  listTabs: () => RightWorkspaceResource[];
  /**
   * Root new file operations (links, mentions, references) resolve against:
   * the file tab's root, else the session's. `null` while it is unavailable.
   */
  currentFileRoot: () => WorkspaceRootRef | null;
  aliasOpenDraftAttachment: (attachmentId: string, previewAliasKey: string) => boolean;
  activatePreviewAlias: (previewAliasKey: string) => boolean;
  /** Pinned tabs are skipped by every close-family command. */
  setTabPinned: (key: string, pinned: boolean) => void;
  closeOtherTabs: (key: string) => Promise<void>;
  closeTabsToRight: (key: string) => Promise<void>;
  closeAllTabs: () => Promise<void>;
}

export type RightWorkspaceResourceKind = RightWorkspaceResource['kind'];
export type RightWorkspaceResourceRenderer = (resource: RightWorkspaceResource) => ReactNode;
export type RightWorkspaceResourceTransitionReason = 'deactivate' | 'close' | 'workspace-close' | 'scope-change';
export type RightWorkspaceResourceCloseResolver = (
  resource: RightWorkspaceResource,
  reason: RightWorkspaceResourceTransitionReason,
) => boolean | Promise<boolean>;

export type RightWorkspaceAction =
  | { type: 'open'; resource: RightWorkspaceResource; standaloneFile?: boolean }
  | { type: 'synchronize'; resource: RightWorkspaceResource }
  | { type: 'activate'; key: string }
  | { type: 'close'; key: string }
  | { type: 'pin'; key: string; pinned: boolean };

export const DEFAULT_RIGHT_WORKSPACE_WIDTH = RIGHT_WORKSPACE_DEFAULT_WIDTH;
export const CONVERSATION_WORKSPACE_LRU_LIMIT = 24;
const RightWorkspaceContext = createContext<RightWorkspaceContextValue | null>(null);
const RightWorkspaceCommandsContext = createContext<RightWorkspaceCommands | null>(null);

export function createDraftConversationWorkspaceScope(projectId: string): ConversationWorkspaceScope {
  return { kind: 'draft', key: `draft:${projectId}`, projectId };
}

export function createConversationWorkspaceScope(input: {
  projectId: string;
  taskId: string;
  taskUuid?: string | null;
  runId: string;
}): ConversationWorkspaceScope {
  return {
    kind: 'conversation',
    key: `conversation:${input.projectId}:${input.taskUuid ?? 'missing-task-uuid'}:${input.runId}`,
    ...input,
  };
}

export function createInitialRightWorkspaceState(): RightWorkspaceSessionState {
  return { tabs: [], activeTabKey: null };
}

function cloneRightWorkspaceState(state: RightWorkspaceSessionState): RightWorkspaceSessionState {
  return { ...state, tabs: [...state.tabs] };
}

interface StoredConversationWorkspace {
  scope: ConversationWorkspaceScope;
  state: RightWorkspaceSessionState;
  presentation: RightWorkspacePresentationState;
}

function createInitialRightWorkspacePresentation(): RightWorkspacePresentationState {
  return { requestedOpen: false, openRevision: 0 };
}

export class ConversationWorkspaceStore {
  private readonly windowListeners = new Set<(scopeKey: string) => void>();

  onWindowRestore(listener: (scopeKey: string) => void) {
    this.windowListeners.add(listener);
    return () => { this.windowListeners.delete(listener); };
  }

  publishWindowRestore(scopeKey: string) {
    this.windowListeners.forEach((listener) => listener(scopeKey));
  }

  private readonly entries = new BoundedLruCache<string, StoredConversationWorkspace>(CONVERSATION_WORKSPACE_LRU_LIMIT);
  private width = RIGHT_WORKSPACE_DEFAULT_WIDTH;
  private widthInitialized = false;
  private widthTouched = false;

  restore(scope: ConversationWorkspaceScope) {
    const stored = this.entries.get(scope.key);
    return stored ? cloneRightWorkspaceState(stored.state) : createInitialRightWorkspaceState();
  }

  peek(scope: ConversationWorkspaceScope) {
    const stored = this.entries.peek(scope.key);
    return stored ? cloneRightWorkspaceState(stored.state) : createInitialRightWorkspaceState();
  }

  save(scope: ConversationWorkspaceScope, state: RightWorkspaceSessionState) {
    const stored = this.entries.peek(scope.key);
    this.put(scope.key, {
      scope,
      state: cloneRightWorkspaceState(state),
      presentation: stored?.presentation ?? createInitialRightWorkspacePresentation(),
    });
  }

  touch(scope: ConversationWorkspaceScope) {
    this.entries.get(scope.key);
  }

  peekShellState(scope: ConversationWorkspaceScope | null, initialWidth?: number): RightWorkspaceShellState {
    const presentation = scope
      ? this.entries.peek(scope.key)?.presentation ?? createInitialRightWorkspacePresentation()
      : createInitialRightWorkspacePresentation();
    return {
      ...presentation,
      width: !this.widthInitialized && initialWidth != null ? initialWidth : this.width,
    };
  }

  hydrateWidth(width: number) {
    if (this.widthTouched) return false;
    const shouldRender = this.widthInitialized && this.width !== width;
    this.widthInitialized = true;
    this.width = width;
    return shouldRender;
  }

  setWidth(width: number) {
    this.widthInitialized = true;
    this.widthTouched = true;
    if (this.width === width) return false;
    this.width = width;
    return true;
  }

  openWorkspace(scope: ConversationWorkspaceScope, { explicit }: { explicit: boolean }) {
    const stored = this.entries.peek(scope.key);
    const presentation = stored?.presentation ?? createInitialRightWorkspacePresentation();
    this.put(scope.key, {
      scope,
      state: cloneRightWorkspaceState(stored?.state ?? createInitialRightWorkspaceState()),
      presentation: {
        ...presentation,
        requestedOpen: true,
        openRevision: explicit ? presentation.openRevision + 1 : presentation.openRevision,
      },
    });
  }

  closeWorkspace(scope: ConversationWorkspaceScope, expected?: { activeTabKey: string; openRevision: number }) {
    const stored = this.entries.peek(scope.key);
    if (!stored?.presentation.requestedOpen) return false;
    // Returning to the same resource can still represent a newer open intent.
    if (expected && (stored.state.activeTabKey !== expected.activeTabKey
      || stored.presentation.openRevision !== expected.openRevision)) return false;
    this.put(scope.key, {
      scope,
      state: cloneRightWorkspaceState(stored.state),
      presentation: {
        ...stored.presentation,
        requestedOpen: false,
      },
    });
    return true;
  }

  // The composer input is shared across workspace selections. Its previews are not run tabs.
  closeDraftInputTabs() {
    for (const key of this.entries.keys()) {
      const entry = this.entries.peek(key);
      if (entry?.scope.kind !== 'draft') continue;
      let state = entry.state;
      for (const tab of entry.state.tabs) {
        if (tab.kind !== 'draft-attachment' && tab.kind !== 'scheduled-task-config') continue;
        state = rightWorkspaceReducer(state, { type: 'close', key: tab.key });
        // Only browser files get a detached object URL owned by the preview tab.
        if (tab.kind === 'draft-attachment' && tab.attachment.file) revokeAttachmentPreviewUrls([tab.attachment]);
      }
      if (state !== entry.state) this.save(entry.scope, state);
    }
  }

  promoteDraft(draft: ConversationWorkspaceScope, conversation: ConversationWorkspaceScope) {
    if (
      draft.kind !== 'draft'
      || conversation.kind !== 'conversation'
      || draft.projectId !== conversation.projectId
    ) return;
    const draftWorkspace = this.entries.peek(draft.key);
    if (!draftWorkspace) return;
    const promotedTabs = draftWorkspace.state.tabs.map((resource) => promoteDraftWorkspaceResource(resource, conversation));
    const promotedKeys = new Map(draftWorkspace.state.tabs.map((tab, index) => [tab.key, promotedTabs[index].key]));
    const promotedActiveTabKey = draftWorkspace.state.activeTabKey == null
      ? null : promotedKeys.get(draftWorkspace.state.activeTabKey) ?? null;
    this.put(conversation.key, {
      scope: conversation,
      state: {
        ...draftWorkspace.state,
        tabs: promotedTabs,
        activeTabKey: promotedActiveTabKey,
        toolKeys: draftWorkspace.state.toolKeys?.flatMap(key => promotedKeys.get(key) ?? []),
      },
      presentation: { ...draftWorkspace.presentation },
    });
    this.entries.delete(draft.key);
  }

  /**
   * 同一会话的 scope 键变化时，把工作区整体带到新 scope。典型场景是 deep link 进入会话页：
   * task uuid 先未知（占位键）、后由运行数据补齐（真实键）。这是身份细化而不是切换
   * 会话，已打开的页签与展开状态不能跟着旧键消失。只对 project / task / run 都相同的
   * 两个会话 scope 生效，方向不限；目标 scope 已有内容时不覆盖。返回是否发生了迁移。
   */
  carryOver(previous: ConversationWorkspaceScope, next: ConversationWorkspaceScope) {
    if (previous.kind !== 'conversation' || next.kind !== 'conversation' || previous.key === next.key) return false;
    if (
      previous.projectId !== next.projectId
      || previous.taskId !== next.taskId
      || previous.runId !== next.runId
    ) return false;
    const source = this.entries.peek(previous.key);
    if (!source || this.entries.peek(next.key)) return false;
    this.put(next.key, {
      scope: next,
      state: {
        ...source.state,
        tabs: source.state.tabs.map((resource) => rebindWorkspaceResourceScope(resource, next.key)),
        activeTabKey: source.state.activeTabKey,
      },
      presentation: { ...source.presentation },
    });
    this.entries.delete(previous.key);
    return true;
  }

  deleteConversation(projectId: string, taskId: string, taskUuid: string) {
    this.discardWhere((stored) => stored.scope.kind === 'conversation' && stored.scope.projectId === projectId && stored.scope.taskId === taskId && stored.scope.taskUuid === taskUuid);
  }

  deleteProject(projectId: string) {
    this.discardWhere((stored) => stored.scope.projectId === projectId);
  }

  private put(key: string, stored: StoredConversationWorkspace) {
    const evicting = this.entries.peek(key) === undefined && this.entries.size >= CONVERSATION_WORKSPACE_LRU_LIMIT;
    const oldestKey = evicting ? this.entries.keys()[0] : undefined;
    const evicted = oldestKey === undefined ? undefined : this.entries.peek(oldestKey);
    this.entries.set(key, stored);
    if (evicted && oldestKey !== key) revokeDraftAttachmentPreviewResources(evicted.state.tabs);
  }

  private discardWhere(predicate: (stored: StoredConversationWorkspace) => boolean) {
    for (const key of this.entries.keys()) {
      const stored = this.entries.peek(key);
      if (!stored || !predicate(stored)) continue;
      revokeDraftAttachmentPreviewResources(stored.state.tabs);
      this.entries.delete(key);
    }
  }

  aliasDraftAttachmentPreview(scopeKey: string, attachmentId: string, previewAliasKey: string) {
    const stored = this.entries.peek(scopeKey);
    if (!stored) return false;
    const key = draftAttachmentWorkspaceResourceKey(scopeKey, attachmentId);
    const index = stored.state.tabs.findIndex((tab) => tab.kind === 'draft-attachment' && tab.key === key);
    if (index < 0) return false;
    const current = stored.state.tabs[index];
    if (current?.kind !== 'draft-attachment') return false;
    if (current.previewAliasKey === previewAliasKey) return true;
    const tabs = stored.state.tabs.slice();
    tabs[index] = { ...current, previewAliasKey };
    this.put(scopeKey, {
      scope: stored.scope,
      state: { ...stored.state, tabs },
      presentation: stored.presentation,
    });
    return true;
  }

  draftAttachmentForPreviewAlias(scopeKey: string, previewAliasKey: string) {
    const stored = this.entries.peek(scopeKey);
    return stored?.state.tabs.find((tab): tab is DraftAttachmentWorkspaceResource => (
      tab.kind === 'draft-attachment' && tab.previewAliasKey === previewAliasKey
    )) ?? null;
  }

  has(scope: ConversationWorkspaceScope) {
    return this.entries.peek(scope.key) !== undefined;
  }

  keys() {
    return this.entries.keys();
  }
}

export function isFileSurface(tab: RightWorkspaceResource) {
  return tab.kind === 'file' || tab.kind === 'file-browser' || tab.kind === 'file-version' || tab.kind === 'file-diff'
    || tab.kind === 'turn-attachment' || tab.kind === 'conversation-asset' || tab.kind === 'acp-image';
}

// Tool identity is for navigation only. Do not replace resource keys or close guards.
export function workspaceToolGroup(tab: RightWorkspaceResource): string | null {
  switch (tab.kind) {
    case 'workflow-view': case 'workflow-edit': case 'auto-config':
      return JSON.stringify(['workflow', tab.locator.projectId, tab.locator.taskUuid ?? tab.locator.taskId, tab.locator.runId]);
    case 'mermaid-diagram': case 'draft-attachment': case 'system-prompt':
    case 'hidden-prompt-section': case 'compaction-summary': case 'raw-frames':
      return tab.kind;
    default: return null;
  }
}

const READONLY_PREVIEW_LIMIT = 12;

function selectResource(state: RightWorkspaceSessionState, resource: RightWorkspaceResource): RightWorkspaceSessionState {
  if (workspaceToolGroup(resource)) {
    const toolKeys = [resource.key, ...(state.toolKeys ?? []).filter(key => key !== resource.key)];
    return { ...state, toolKeys, activeTabKey: resource.key };
  }
  if (!isFileSurface(resource)) return { ...state, activeTabKey: resource.key };
  const previews = state.tabs.filter(isFileSurface);
  const byKey = new Map(previews.map(tab => [tab.key, tab]));
  const recent = new Set([resource.key, ...(state.previewKeys ?? []), ...byKey.keys()]);
  let remaining = READONLY_PREVIEW_LIMIT;
  const previewKeys: string[] = [];
  for (const key of recent) {
    const tab = byKey.get(key);
    if (!tab) continue;
    // Editable attachments must always pass through their close guard.
    if (tab.kind !== 'turn-attachment' && tab.kind !== 'file-browser' && tab.kind !== 'file' && !('gitSource' in tab)) {
      if (!remaining) { byKey.delete(key); continue; }
      remaining--;
    }
    previewKeys.push(key);
  }
  const tabs = byKey.size === previews.length ? state.tabs
    : state.tabs.filter(tab => !isFileSurface(tab) || byKey.has(tab.key));
  return { ...state, tabs, previewKeys, activeTabKey: resource.key };
}

export function rightWorkspaceReducer(state: RightWorkspaceSessionState, action: RightWorkspaceAction): RightWorkspaceSessionState {
  switch (action.type) {
    case 'open': {
      const fileProjectId = action.resource.kind === 'file' ? action.resource.projectId : null;
      const existingFileBrowser = fileProjectId
        ? state.tabs.find((tab): tab is FileBrowserWorkspaceResource => tab.kind === 'file-browser' && tab.projectId === fileProjectId)
        : null;
      const resource: RightWorkspaceResource = action.resource.kind === 'file' && !action.standaloneFile
        ? {
          kind: 'file-browser' as const,
          key: fileBrowserWorkspaceResourceKey(action.resource.projectId),
          scopeKey: action.resource.scopeKey,
          projectId: action.resource.projectId,
          root: existingFileBrowser?.root
            ?? { kind: 'available' as const, workspacePath: action.resource.workspacePath },
          browseMain: existingFileBrowser?.browseMain ?? false,
          title: existingFileBrowser?.title ?? action.resource.title,
          description: existingFileBrowser?.description ?? action.resource.description,
          attention: action.resource.attention,
          selectedFile: action.resource,
        }
        : action.resource;
      const existing = state.tabs.find((tab) => tab.key === resource.key);
      // Opening a resource updates its payload, not the user's pin on this tab.
      const opened = existing?.pinned && existing.scopeKey === resource.scopeKey && resource.pinned === undefined
        ? { ...resource, pinned: true } : resource;
      const tabs = existing
        ? state.tabs.map((tab) => tab === existing ? opened : tab)
        : [...state.tabs, opened];
      return selectResource({ ...state, tabs }, opened);
    }
    case 'synchronize': {
      const existing = state.tabs.findIndex((tab) => tab.key === action.resource.key);
      if (existing < 0) return state;
      return {
        ...state,
        tabs: state.tabs.map((tab, index) => index === existing ? action.resource : tab),
      };
    }
    case 'activate': {
      const target = state.tabs.find(tab => tab.key === action.key);
      return target ? selectResource(state, target) : state;
    }
    case 'pin': {
      if (state.tabs.every(tab => tab.key !== action.key || Boolean(tab.pinned) === action.pinned)) return state;
      return { ...state, tabs: state.tabs.map(tab => tab.key === action.key ? { ...tab, pinned: action.pinned } : tab) };
    }
    case 'close': {
      const index = state.tabs.findIndex((tab) => tab.key === action.key);
      if (index < 0) return state;
      const tabs = state.tabs.filter((tab) => tab.key !== action.key);
      const previewKeys = state.previewKeys?.filter(key => key !== action.key);
      const nextPreview = isFileSurface(state.tabs[index]) ? previewKeys?.[0] : null;
      const group = workspaceToolGroup(state.tabs[index]);
      const toolKeys = group ? state.toolKeys?.filter(key => key !== action.key) : state.toolKeys;
      const next = { ...state, tabs, previewKeys, toolKeys };
      if (state.activeTabKey !== action.key) return next;
      // The adjacent tab identifies a tool, not necessarily its selected view.
      const adjacent = tabs[Math.min(index, tabs.length - 1)];
      if (!adjacent) return { ...next, activeTabKey: null };
      const byKey = new Map(tabs.map(tab => [tab.key, tab]));
      const recentIn = (id: string | null) => {
        if (!id) return undefined;
        for (const key of toolKeys ?? []) {
          const tab = byKey.get(key);
          if (tab && workspaceToolGroup(tab) === id) return tab;
        }
        return tabs.find(tab => workspaceToolGroup(tab) === id);
      };
      const sibling = nextPreview ? byKey.get(nextPreview) : recentIn(group);
      const active = sibling ?? (isFileSurface(adjacent)
        ? byKey.get(previewKeys?.[0] ?? '') : recentIn(workspaceToolGroup(adjacent))) ?? adjacent;
      return selectResource(next, active);
    }
  }
}

function promoteDraftWorkspaceResource(
  resource: RightWorkspaceResource,
  conversation: Extract<ConversationWorkspaceScope, { kind: 'conversation' }>,
): RightWorkspaceResource {
  const scopeKey = conversation.key;
  if (resource.kind === 'draft-attachment') {
    return {
      ...resource,
      key: draftAttachmentWorkspaceResourceKey(scopeKey, resource.attachment.id),
      scopeKey,
    };
  }
  if (resource.kind === 'scheduled-task-config') {
    return {
      ...resource,
      key: scheduledTaskConfigWorkspaceResourceKey(scopeKey),
      scopeKey,
    };
  }
  if (resource.kind === 'file-browser') {
    return {
      ...resource,
      scopeKey,
      selectedFile: resource.selectedFile
        ? { ...resource.selectedFile, scopeKey }
        : resource.selectedFile,
    };
  }
  return { ...resource, scopeKey };
}

/// 把页签归到新的 scope 键下（资源自身的键不变，所以组件实例与交互状态得以保留）。
function rebindWorkspaceResourceScope(resource: RightWorkspaceResource, scopeKey: string): RightWorkspaceResource {
  if (resource.kind === 'file-browser' && resource.selectedFile) {
    return { ...resource, scopeKey, selectedFile: { ...resource.selectedFile, scopeKey } };
  }
  return { ...resource, scopeKey };
}

const DEFAULT_SCOPE = createDraftConversationWorkspaceScope('default');

export function RightWorkspaceProvider({
  initialWidth,
  scope = DEFAULT_SCOPE,
  store,
  workLocation = null,
  interceptOpen,
  children,
}: {
  initialWidth?: number;
  scope?: ConversationWorkspaceScope | null;
  store?: ConversationWorkspaceStore;
  /** Work location of the presented session; `null` uses the project root. */
  workLocation?: SessionWorkLocationVm | null;
  interceptOpen?: (resource: RightWorkspaceResource) => Promise<boolean>;
  children: ReactNode;
}) {
  const workspaceFileReferenceBridge = useWorkspaceFileReferenceBridgeState();
  const internalStoreRef = useRef<ConversationWorkspaceStore | null>(null);
  if (!internalStoreRef.current) internalStoreRef.current = new ConversationWorkspaceStore();
  const effectiveStore = store ?? internalStoreRef.current;
  // openRevision tracks committed presentation, not the order of still-pending user actions.
  const intent = useRef(0);
  useLayoutEffect(() => () => { intent.current++; }, [scope?.key, effectiveStore]);
  const scopeRef = useRef(scope);
  scopeRef.current = scope;
  const sessionRoot = workspaceTabRootForLocation(workLocation);
  const sessionRootRef = useRef(sessionRoot);
  sessionRootRef.current = sessionRoot;
  const sessionRootIdentity = `${sessionRoot.kind}:${sessionRoot.kind === 'unavailable' ? sessionRoot.reason : ''}:${normalizeWorkspacePath(sessionRoot.workspacePath) ?? ''}`;
  const [conversationDirectoryEntry, setConversationDirectoryEntryState] = useState<ConversationDirectoryWorkspaceEntry | null>(null);
  const [revision, render] = useReducer((currentRevision) => currentRevision + 1, 0);
  useEffect(() => effectiveStore.onWindowRestore((key) => {
    if (scopeRef.current?.key === key) render();
  }), [effectiveStore]);
  const rendererRegistryRef = useRef(new Map<RightWorkspaceResourceKind, RightWorkspaceResourceRenderer>());
  const closeResolverRegistryRef = useRef(new Map<RightWorkspaceResourceKind, RightWorkspaceResourceCloseResolver>());
  const previousScopeRef = useRef<ConversationWorkspaceScope | null>(scope);
  // 供离开处理识别“上一次渲染所在的 scope”（渲染阶段的迁移判断另用 previousScopeRef）。
  const lastRenderedScopeRef = useRef<ConversationWorkspaceScope | null>(scope);
  // 同一会话的 scope 身份细化（deep link 进入后 task uuid 由占位变为已知等）：在本次
  // 渲染读取状态之前就把工作区带到新 scope。放在 effect 里会晚一帧——那一帧新 scope 下
  // 没有页签，已打开的 Tab 会被卸载重建。迁移是幂等的，重复渲染无副作用。
  if (
    scope
    && previousScopeRef.current
    && previousScopeRef.current !== scope
    && previousScopeRef.current.key !== scope.key
  ) {
    effectiveStore.carryOver(previousScopeRef.current, scope);
  }
  previousScopeRef.current = scope;
  const [rendererRevision, renderRenderer] = useReducer((currentRevision) => currentRevision + 1, 0);
  const peekProjectedState = useCallback((targetScope: ConversationWorkspaceScope) => (
    projectWorkspaceTabRoots(
      effectiveStore.peek(targetScope),
      sessionRootRef.current,
    )
  ), [effectiveStore]);
  const sessionState = useMemo(
    () => scope ? peekProjectedState(scope) : createInitialRightWorkspaceState(),
    [peekProjectedState, revision, scope, sessionRootIdentity],
  );
  const shellState = useMemo(
    () => effectiveStore.peekShellState(scope, initialWidth),
    [effectiveStore, initialWidth, revision, scope],
  );

  useEffect(() => {
    if (scope) effectiveStore.touch(scope);
  }, [effectiveStore, scope]);

  // 真正切换到别的会话时才走离开处理；同一会话的身份细化已在渲染阶段把工作区带走，
  // 此时新旧 scope 键下的状态一致，离开处理不会触发（旧键已无内容）。
  useEffect(() => {
    const previous = lastRenderedScopeRef.current;
    lastRenderedScopeRef.current = scope;
    if (!previous || previous.key === scope?.key) return;
    const previousState = effectiveStore.peek(previous);
    const active = previousState.tabs.find((tab) => tab.key === previousState.activeTabKey);
    if (active) void closeResolverRegistryRef.current.get(active.kind)?.(active, 'scope-change');
  }, [effectiveStore, scope]);

  useEffect(() => {
    if (initialWidth == null || !effectiveStore.hydrateWidth(initialWidth)) return;
    render();
  }, [effectiveStore, initialWidth]);

  const commit = useCallback((action: RightWorkspaceAction) => {
    const currentScope = scopeRef.current;
    if (!currentScope) return null;
    const current = peekProjectedState(currentScope);
    if (
      (action.type === 'open' || action.type === 'synchronize')
      && action.resource.scopeKey !== currentScope.key
    ) return null;
    const next = rightWorkspaceReducer(current, action);
    if (next === current) return null;
    effectiveStore.save(currentScope, next);
    return next;
  }, [effectiveStore, peekProjectedState]);
  const openResource = useCallback(async (resource: RightWorkspaceResource) => {
    if (resource.scopeKey !== scopeRef.current?.key) return;
    const request = ++intent.current;
    if (interceptOpen && await interceptOpen(resource)) return;
    if (request !== intent.current) return;
    if (workspaceWindowOwner(resource) && await focusWorkspaceWindow(resource)) return;
    if (request !== intent.current) return;
    const currentScope = scopeRef.current;
    if (!currentScope) return;
    const current = peekProjectedState(currentScope);
    if (current.activeTabKey && current.activeTabKey !== resource.key) {
      const active = current.tabs.find((tab) => tab.key === current.activeTabKey);
      if (active && await closeResolverRegistryRef.current.get(active.kind)?.(active, 'deactivate') === false) return;
    }
    if (request !== intent.current) return;
    const fileTree = resource.kind === 'file' && current.tabs.find((tab) => tab.kind === 'file-browser' && tab.projectId === resource.projectId);
    const standaloneFile = Boolean(resource.kind === 'file' && (current.tabs.some((tab) => tab.key === resource.key) || (fileTree && workspaceWindowOwner(fileTree))));
    if (!commit({ type: 'open', resource, standaloneFile })) return;
    effectiveStore.openWorkspace(currentScope, { explicit: true });
    render();
  }, [commit, effectiveStore, interceptOpen, peekProjectedState]);
  const getResource = useCallback((key: string) => {
    const currentScope = scopeRef.current;
    if (!currentScope) return null;
    return peekProjectedState(currentScope).tabs.find((tab) => tab.key === key) ?? null;
  }, [peekProjectedState]);
  const rememberTerminalSelection = useCallback((resource: RightWorkspaceResource, scopeKey: string | null, sessionId: string | null) => {
    if (resource.kind !== 'terminal' || getResource(resource.key) !== resource) return;
    if (resource.selection?.scopeKey === scopeKey && resource.selection.sessionId === sessionId) return;
    if (!resource.selection && !sessionId) return;
    if (commit({ type: 'synchronize', resource: { ...resource, selection: { scopeKey, sessionId } } })) render();
  }, [commit, getResource]);
  /** Drops a consumed "在此目录打开终端" request so later sessions follow the workspace selection again. */
  const clearTerminalInitialCwd = useCallback((resource: RightWorkspaceResource) => {
    if (resource.kind !== 'terminal' || !resource.initialCwd || getResource(resource.key) !== resource) return;
    const { initialCwd: _dropped, ...rest } = resource;
    if (commit({ type: 'synchronize', resource: rest as TerminalWorkspaceResource })) render();
  }, [commit, getResource]);
  const currentFileRoot = useCallback((): WorkspaceRootRef | null => {
    const currentScope = scopeRef.current;
    if (!currentScope) return null;
    const fileBrowser = peekProjectedState(currentScope).tabs.find(
      (tab): tab is FileBrowserWorkspaceResource => tab.kind === 'file-browser' && tab.projectId === currentScope.projectId,
    );
    const root = fileBrowser?.root ?? sessionRootRef.current;
    return root.kind === 'available' ? workspaceRootRef(currentScope.projectId, root.workspacePath) : null;
  }, [peekProjectedState]);
  const openWorkspace = useCallback(() => {
    intent.current++;
    const currentScope = scopeRef.current;
    if (!currentScope) return;
    effectiveStore.openWorkspace(currentScope, { explicit: true });
    render();
  }, [effectiveStore]);
  const activateResource = useCallback(async (key: string, explicit: boolean, alias?: string) => {
    if (!scope || scopeRef.current?.key !== scope.key) return;
    const request = ++intent.current;
    const current = peekProjectedState(scope);
    const target = current.tabs.find((tab) => tab.key === key);
    if (!target || (alias !== undefined && (target.kind !== 'draft-attachment' || target.previewAliasKey !== alias))) return;
    if (workspaceWindowOwner(target) && await focusWorkspaceWindow(target)) return;
    if (request !== intent.current) return;
    if (current.activeTabKey && current.activeTabKey !== key) {
      const active = current.tabs.find((tab) => tab.key === current.activeTabKey);
      if (active && await closeResolverRegistryRef.current.get(active.kind)?.(active, 'deactivate') === false) return;
    }
    if (request !== intent.current || scopeRef.current?.key !== scope.key) return;
    if (alias !== undefined && effectiveStore.draftAttachmentForPreviewAlias(scope.key, alias) !== target) return;
    if (!commit({ type: 'activate', key })) return;
    effectiveStore.openWorkspace(scope, { explicit });
    render();
  }, [commit, effectiveStore, peekProjectedState, scope]);
  const activateTab = useCallback((key: string) => activateResource(key, true), [activateResource]);
  const closeTab = useCallback(async (key: string) => {
    if (!scope || scopeRef.current?.key !== scope.key) return;
    const current = peekProjectedState(scope);
    const resource = current.tabs.find((tab) => tab.key === key);
    if (!resource) return;
    // Closing independent draft tabs is not navigation. Only an active close supersedes a switch.
    if (current.activeTabKey === key) intent.current++;
    const request = intent.current;
    const resolve = closeResolverRegistryRef.current.get(resource.kind);
    if (resolve) {
      // Projection can allocate a new tab when the worktree root changes.
      const original = effectiveStore.peek(scope).tabs.find(tab => tab.key === key);
      if (await resolve(resource, 'close') === false || scopeRef.current?.key !== scope.key) return;
      const latest = effectiveStore.peek(scope);
      if (latest.tabs.find(tab => tab.key === key) !== original
        || (latest.activeTabKey === key && request !== intent.current)) return;
    }
    if (!commit({ type: 'close', key })) return;
    render();
  }, [commit, effectiveStore, peekProjectedState, scope]);
  const aliasOpenDraftAttachment = useCallback((attachmentId: string, previewAliasKey: string) => {
    const currentScope = scopeRef.current;
    if (!currentScope) return false;
    return effectiveStore.aliasDraftAttachmentPreview(currentScope.key, attachmentId, previewAliasKey);
  }, [effectiveStore]);
  const activatePreviewAlias = useCallback((previewAliasKey: string) => {
    const currentScope = scopeRef.current;
    if (!currentScope) return false;
    const tab = effectiveStore.draftAttachmentForPreviewAlias(currentScope.key, previewAliasKey);
    if (!tab) return false;
    // Matching the alias consumes the click even if the active editor vetoes navigation.
    void activateResource(tab.key, false, previewAliasKey);
    return true;
  }, [activateResource, effectiveStore]);
  const setTabPinned = useCallback((key: string, pinned: boolean) => {
    if (!scope || scopeRef.current?.key !== scope.key) return;
    if (commit({ type: 'pin', key, pinned })) render();
  }, [commit, scope]);
  // Close-family commands reuse closeTab so each resource's close resolver can veto (unsaved edits).
  const closeTabs = useCallback(async (keys: string[]) => {
    for (const key of keys) await closeTab(key);
  }, [closeTab]);
  const closeOtherTabs = useCallback(async (key: string) => {
    if (!scope) return;
    const current = peekProjectedState(scope);
    // A stale anchor (tab already closed) must not turn "close others" into "close everything".
    if (!current.tabs.some(tab => tab.key === key)) return;
    await closeTabs(current.tabs.filter(tab => tab.key !== key && !tab.pinned).map(tab => tab.key));
  }, [closeTabs, peekProjectedState, scope]);
  const closeTabsToRight = useCallback(async (key: string) => {
    if (!scope) return;
    const current = peekProjectedState(scope);
    const index = current.tabs.findIndex(tab => tab.key === key);
    if (index < 0) return;
    await closeTabs(current.tabs.slice(index + 1).filter(tab => !tab.pinned).map(tab => tab.key));
  }, [closeTabs, peekProjectedState, scope]);
  const closeAllTabs = useCallback(async () => {
    if (!scope) return;
    const current = peekProjectedState(scope);
    await closeTabs(current.tabs.filter(tab => !tab.pinned).map(tab => tab.key));
  }, [closeTabs, peekProjectedState, scope]);
  const closeWorkspace = useCallback(async () => {
    if (!scope || scopeRef.current?.key !== scope.key) return;
    const request = ++intent.current;
    const current = peekProjectedState(scope);
    const active = current.tabs.find((tab) => tab.key === current.activeTabKey);
    const expected = active && { activeTabKey: active.key, openRevision: effectiveStore.peekShellState(scope).openRevision };
    const resolve = active && closeResolverRegistryRef.current.get(active.kind);
    if (active && resolve && await resolve(active, 'workspace-close') === false) return;
    if (request === intent.current && scopeRef.current?.key === scope.key && effectiveStore.closeWorkspace(scope, expected)) render();
  }, [effectiveStore, peekProjectedState, scope]);
  const setWidth = useCallback((nextWidth: number) => {
    if (effectiveStore.setWidth(nextWidth)) render();
  }, [effectiveStore]);
  const setConversationDirectoryEntry = useCallback((entry: ConversationDirectoryWorkspaceEntry | null) => {
    setConversationDirectoryEntryState(entry);
    if (!entry) return;
    const resource: ConversationDirectoryWorkspaceResource = {
      ...entry,
      key: conversationDirectoryWorkspaceResourceKey(entry.locator),
    };
    if (commit({ type: 'synchronize', resource })) render();
  }, [commit]);
  const renderResource = useCallback((resource: RightWorkspaceResource) => rendererRegistryRef.current.get(resource.kind)?.(resource) ?? null, []);
  const refreshResourceRenderers = useCallback(() => {
    renderRenderer();
  }, []);
  const registerResourceRenderer = useCallback((kind: RightWorkspaceResourceKind, renderer: RightWorkspaceResourceRenderer) => {
    rendererRegistryRef.current.set(kind, renderer);
    renderRenderer();
    return () => {
      if (rendererRegistryRef.current.get(kind) !== renderer) return;
      rendererRegistryRef.current.delete(kind);
      renderRenderer();
    };
  }, []);
  const registerResourceCloseResolver = useCallback((kind: RightWorkspaceResourceKind, resolver: RightWorkspaceResourceCloseResolver) => {
    closeResolverRegistryRef.current.set(kind, resolver);
    return () => {
      if (closeResolverRegistryRef.current.get(kind) === resolver) closeResolverRegistryRef.current.delete(kind);
    };
  }, []);
  const value = useMemo(() => ({
    ...sessionState,
    ...shellState,
    scopeKey: scope?.key ?? null,
    projectId: scope?.projectId ?? null,
    conversationDirectoryEntry: conversationDirectoryEntry?.scopeKey === scope?.key ? conversationDirectoryEntry : null,
    setConversationDirectoryEntry,
    rememberTerminalSelection,
    clearTerminalInitialCwd,
    openResource,
    openWorkspace,
    activateTab,
    closeTab,
    closeWorkspace,
    setWidth,
    renderResource,
    refreshResourceRenderers,
    registerResourceRenderer,
    registerResourceCloseResolver,
  }), [activateTab, clearTerminalInitialCwd, closeTab, closeWorkspace, conversationDirectoryEntry, openResource, openWorkspace, refreshResourceRenderers, registerResourceCloseResolver, registerResourceRenderer, renderResource, rendererRevision, scope?.key, scope?.projectId, sessionState, rememberTerminalSelection, setConversationDirectoryEntry, setWidth, shellState]);
  const commands = useMemo<RightWorkspaceCommands>(() => ({
    scopeKey: scope?.key ?? null,
    projectId: scope?.projectId ?? null,
    openResource,
    closeTab,
    getResource,
    listTabs: () => { const current = scopeRef.current; return current ? peekProjectedState(current).tabs : []; },
    currentFileRoot,
    aliasOpenDraftAttachment,
    activatePreviewAlias,
    setTabPinned,
    closeOtherTabs,
    closeTabsToRight,
    closeAllTabs,
  }), [activatePreviewAlias, aliasOpenDraftAttachment, closeOtherTabs, closeTab, closeTabsToRight, closeAllTabs, currentFileRoot, getResource, openResource, peekProjectedState, scope?.key, scope?.projectId, setTabPinned]);
  return (
    <WorkspaceFileReferenceBridgeProvider
      bridge={workspaceFileReferenceBridge.bridge}
      commands={workspaceFileReferenceBridge.commands}
    >
      <RightWorkspaceCommandsContext.Provider value={commands}>
        <RightWorkspaceContext.Provider value={value}>{children}</RightWorkspaceContext.Provider>
      </RightWorkspaceCommandsContext.Provider>
    </WorkspaceFileReferenceBridgeProvider>
  );
}

export function useRightWorkspace() {
  const value = useContext(RightWorkspaceContext);
  if (!value) throw new Error('useRightWorkspace must be used inside RightWorkspaceProvider');
  return value;
}

export function useOptionalRightWorkspace() {
  return useContext(RightWorkspaceContext);
}

export function useRightWorkspaceCommands() {
  const value = useContext(RightWorkspaceCommandsContext);
  if (!value) throw new Error('useRightWorkspaceCommands must be used inside RightWorkspaceProvider');
  return value;
}

export function useOptionalRightWorkspaceCommands() {
  return useContext(RightWorkspaceCommandsContext);
}

export function agentTranscriptResourceKey(locator: AgentTranscriptLocator) {
  return [
    locator.projectId,
    locator.taskUuid ?? 'missing-task-uuid',
    locator.runId,
    locator.roundId,
    locator.nodeId,
    locator.attemptId,
    locator.outerNodeId ?? '',
    locator.outerAttemptId ?? '',
    locator.branchId,
  ].join(':');
}

export function conversationRunWorkspaceResourceKey(kind: 'workflow-view' | 'workflow-edit' | 'auto-config', locator: ConversationRunLocator) {
  return `${kind}:${locator.projectId}:${locator.taskUuid ?? 'missing-task-uuid'}:${locator.runId}`;
}

export function fileBrowserWorkspaceResourceKey(projectId: string) {
  return `file-browser:${projectId}`;
}

export function browserWorkspaceResourceKey() {
  return 'browser';
}

export function sourceControlWorkspaceResourceKey(projectId: string) {
  return `source-control:${projectId}`;
}

/**
 * Point file and source-control tabs at the session's work location. A file
 * selected under a different root is a different file and is deselected; one
 * whose root became unavailable stays selected so returning restores it.
 */
export function projectWorkspaceTabRoots(
  state: RightWorkspaceSessionState,
  sessionRoot: WorkspaceTabRoot,
): RightWorkspaceSessionState {
  let changed = false;
  const tabs = state.tabs.map((tab) => {
    if (tab.kind !== 'source-control' && tab.kind !== 'file-browser') return tab;
    const browseMain = sessionRoot.kind === 'unavailable' && tab.browseMain;
    const root = effectiveWorkspaceTabRoot(sessionRoot, browseMain);
    if (tab.browseMain === browseMain && sameWorkspaceTabRoot(tab.root, root)) return tab;
    changed = true;
    if (tab.kind === 'source-control') return { ...tab, root, browseMain };
    const selectedFile = tab.selectedFile
      && !tab.selectedFile.source
      && root.kind === 'available'
      && !sameWorkspacePath(tab.selectedFile.workspacePath, root.workspacePath)
      ? null
      : tab.selectedFile;
    return { ...tab, root, browseMain, selectedFile };
  });
  return changed ? { ...state, tabs } : state;
}

export { MAIN_WORKSPACE_TAB_ROOT };

export function scheduledTaskConfigWorkspaceResourceKey(scopeKey: string) {
  return `scheduled-task-config:${scopeKey}`;
}

export function mermaidDiagramWorkspaceResourceKey(scopeKey: string, source: string) {
  return `mermaid-diagram:${scopeKey}:${mermaidSourceDigest(source)}`;
}

export function gitFileComparisonWorkspaceResourceKey(projectId: string, source: import('@/types').GitComparisonSourceVm) {
  const workspacePath = source.workspacePath?.replaceAll('\\', '/') ?? 'main';
  if (source.kind === 'workspace') {
    return `git-diff:${projectId}:${workspacePath}:workspace:${source.area}:${source.path}`;
  }
  if (source.kind === 'commit') {
    return `git-diff:${projectId}:${workspacePath}:commit:${source.beforeOid ?? ''}:${source.beforePath ?? ''}:${source.afterOid}:${source.path}`;
  }
  return `git-diff:${projectId}:${workspacePath}:github-pr:${source.host}:${source.repository}:${source.prNumber}:${source.baseOid}:${source.headOid}:${source.beforePath ?? ''}:${source.path}`;
}

export function gitDiffReviewWorkspaceResourceKey(projectId: string, reviewSessionId: string) {
  return `git-diff-review:${projectId}:${reviewSessionId}`;
}

export function conversationDirectoryWorkspaceResourceKey(locator: ConversationDirectoryWorkspaceResource['locator']) {
  return ['conversation-directory', locator.projectId, locator.taskUuid ?? 'missing-task-uuid', locator.runId].join(':');
}

export function conversationDirectoryWorkspaceDataKey(locator: ConversationDirectoryWorkspaceResource['locator']) {
  return [locator.projectId, locator.taskUuid ?? 'missing-task-uuid', locator.runId, locator.roundId, locator.outerNodeId ?? '', locator.outerAttemptId ?? '', locator.nodeId, locator.attemptId].join(':');
}

export function fileWorkspaceResourceKey(projectId: string, canonicalPath: string) {
  return `file:${projectId}:${normalizeWorkspacePath(canonicalPath) ?? ''}`;
}

export function acpAttemptWorkspaceResourceKey(kind: 'system-prompt' | 'raw-frames', locator: AcpAttemptWorkspaceLocator) {
  return [
    kind,
    locator.projectId,
    locator.taskUuid ?? 'missing-task-uuid',
    locator.runId,
    locator.roundId,
    locator.nodeId,
    locator.attemptId,
    locator.outerNodeId ?? '',
    locator.outerAttemptId ?? '',
    locator.branchId,
  ].join(':');
}

export function taskInputAttachmentPath(name: string) {
  return `task-inputs/${name}`;
}

export function sentAttachmentPreviewAliasKey(input: {
  assetKind: 'input-attachment';
  locator: AcpAttemptWorkspaceLocator;
  name: string;
}) {
  return conversationAssetWorkspaceResourceKey(input.assetKind, input.locator, input.name, taskInputAttachmentPath(input.name));
}

export function detachDraftAttachmentPreview(attachment: AttachmentItem): AttachmentItem {
  if (!attachment.file || !attachment.previewUrl?.startsWith('blob:')) return { ...attachment };
  return {
    ...attachment,
    previewUrl: URL.createObjectURL(attachment.file),
  };
}

export function revokeDraftAttachmentPreviewResources(tabs: readonly RightWorkspaceResource[]) {
  revokeAttachmentPreviewUrls(tabs.flatMap((tab) => tab.kind === 'draft-attachment' ? [tab.attachment] : []));
}

function canonicalTaskInputPath(path: string | null | undefined, name: string) {
  const normalized = path?.replaceAll('\\', '/') ?? '';
  return normalized.startsWith('task-inputs/') ? normalized : taskInputAttachmentPath(name);
}

/** One tab per delivery file. A new revision of the same file replaces the tab instead of adding one. */
export function remoteDeliveryFileWorkspaceResourceKey(delivery: RemoteDeliveryFileLocator) {
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = delivery.locator;
  return ['conversation-asset', 'remote-delivery-file', workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId, delivery.field].join(':');
}

export function conversationAssetWorkspaceResourceKey(
  assetKind: ConversationAssetKind,
  locator: AcpAttemptWorkspaceLocator,
  name: string,
  path?: string | null,
) {
  if (assetKind === 'input-attachment') {
    return [
      'conversation-asset',
      assetKind,
      locator.projectId,
      locator.taskUuid ?? locator.taskId,
      canonicalTaskInputPath(path, name),
    ].join(':');
  }
  return [
    'conversation-asset',
    assetKind,
    locator.projectId,
    locator.taskUuid ?? 'missing-task-uuid',
    locator.runId,
    locator.roundId,
    locator.nodeId,
    locator.attemptId,
    locator.outerNodeId ?? '',
    locator.outerAttemptId ?? '',
    locator.branchId,
    path ?? name,
  ].join(':');
}

export function hiddenPromptSectionWorkspaceResourceKey(locator: HiddenPromptSectionWorkspaceLocator) {
  return [
    'hidden-prompt-section',
    locator.projectId,
    locator.taskUuid ?? 'missing-task-uuid',
    locator.runId,
    locator.roundId,
    locator.nodeId,
    locator.attemptId,
    locator.outerNodeId ?? '',
    locator.outerAttemptId ?? '',
    locator.branchId,
    locator.eventId,
    locator.eventSeq,
    locator.partIndex,
  ].join(':');
}

export function createCompactionSummaryWorkspaceResource(input: {
  scopeKey: string;
  title: string;
  locator: AcpAttemptWorkspaceLocator;
  eventId: string;
}): CompactionSummaryWorkspaceResource {
  return {
    kind: 'compaction-summary',
    key: JSON.stringify(['compaction-summary', input.locator.projectId,
      input.locator.taskUuid ?? input.locator.taskId, input.locator.runId,
      input.locator.roundId, input.locator.nodeId, input.locator.attemptId,
      input.locator.outerNodeId ?? null, input.locator.outerAttemptId ?? null,
      input.locator.branchId, input.eventId]),
    scopeKey: input.scopeKey,
    title: input.title,
    attention: false,
    locator: { ...input.locator, eventId: input.eventId },
  };
}

export function createHiddenPromptSectionWorkspaceResource(input: {
  scopeKey: string;
  title: string;
  locator: AcpAttemptWorkspaceLocator;
  eventId: string;
  eventSeq: number;
  partIndex: number;
}): HiddenPromptSectionWorkspaceResource {
  const locator: HiddenPromptSectionWorkspaceLocator = {
    ...input.locator,
    eventId: input.eventId,
    eventSeq: input.eventSeq,
    partIndex: input.partIndex,
  };
  return {
    kind: 'hidden-prompt-section',
    key: hiddenPromptSectionWorkspaceResourceKey(locator),
    scopeKey: input.scopeKey,
    title: input.title,
    description: null,
    attention: false,
    locator,
  };
}

export function draftAttachmentWorkspaceResourceKey(scopeKey: string, attachmentId: string) {
  return ['draft-attachment', scopeKey, attachmentId].join(':');
}

export function createDraftAttachmentWorkspaceResource(input: {
  scopeKey: string;
  projectId: string;
  attachment: AttachmentItem;
}): DraftAttachmentWorkspaceResource {
  return {
    kind: 'draft-attachment',
    key: draftAttachmentWorkspaceResourceKey(input.scopeKey, input.attachment.id),
    scopeKey: input.scopeKey,
    projectId: input.projectId,
    title: input.attachment.name,
    description: input.attachment.path ?? null,
    attention: false,
    attachment: detachDraftAttachmentPreview(input.attachment),
  };
}
