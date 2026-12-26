import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { revokeAttachmentPreviewUrls, type AttachmentItem } from './attachment-service';
import type { ConversationDirectConfigVm, ForgeSourceItemVm, RemoteQueueLocator, ScheduledTaskConfig } from '@/types';
import type { ComposerQuote, ComposerWorkspaceFileRef } from './composer-context';
import type { UserPromptRole } from '@/types';

/**
 * 首页会话发起 composer 的未提交草稿。
 *
 * 设计原因：composer 的正文与附件属于同一未提交生命周期，
 * 原先作为组件本地 useState，在离开会话主页时会随 ConversationComposer
 * 卸载而丢失。此状态上提后，普通跨页面导航、打开其他会话或设置页都
 * 不会清空草稿，与 createTaskDraft 跨页面保留同一心智。
 */
/**
 * 工作流铸造（入口 A）的「预填 + 发送时组装」绑定。
 *
 * 会话里点「铸造为工作流」只读取源会话摘要预填 composer 并记下这份绑定；发送时若草稿
 * 仍带绑定，则以 forgeSourceTaskId 走 create_conversation_run——后端固定 workflow-forge
 * 角色、注入源会话隐藏材料并标记 origin=Forge。删 chip 只清绑定、正文保留，草稿降级为
 * 普通本地会话。
 */
export interface ConversationComposerForgeBinding {
  /// 源会话 task id（后端据此组装隐藏材料；入口 B/C 为空）。
  sourceTaskId?: string;
  /// 入口 A 的可见分支及可选的助手回复定位。
  sourceSession?: import('../types').ForgeSourceSessionVm;
  /// 入口 B/C 的素材清单（与 sourceTaskId 互斥）。
  sourceItems?: ForgeSourceItemVm[];
  /// 对话式修改（方案 §5.9）：既有模板 id（反投影为 Spec 初始基线）。
  sourceTemplateId?: string;
  /// 源所属项目（须与 composer 当前项目一致，发送前校验）。
  sourceProjectId: string;
  /// 标题，仅用于绑定 chip 展示。
  title: string;
}

/**
 * 需求管理里选中的远程任务。发送时不创建普通会话，而是领取并执行这条任务：
 * 编辑区正文就是本次执行的提示词，发送前可以修改。
 */
export interface ConversationComposerRemoteTaskBinding {
  /// 任务定位；发送时按它领取并启动。
  locator: RemoteQueueLocator;
  /// 预览到的需求描述原文；领取后与任务正文核对，不一致则拒绝启动。
  sourceContent: string;
  /// 标题，仅用于任务标记展示。
  title: string;
}

export interface ConversationComposerDraftState {
  content: string;
  role?: UserPromptRole | null;
  attachments: AttachmentItem[];
  workspaceFiles: ComposerWorkspaceFileRef[];
  quotes: ComposerQuote[];
  /// 当前工作流铸造绑定（null = 非铸造草稿）。
  forge: ConversationComposerForgeBinding | null;
  /// 本草稿在各工作空间显式选择的 Direct 配置，随草稿清理。
  directSelectionsByProject?: ReadonlyMap<string, ConversationDirectConfigVm>;
  /// 一次发送只能创建普通会话、领取远程任务或创建定时任务。
  submission:
    | { kind: 'send' }
    | { kind: 'remote-task'; binding: ConversationComposerRemoteTaskBinding }
    | { kind: 'scheduled-task'; config: ScheduledTaskConfig | null };
}

export function createInitialConversationComposerDraft(): ConversationComposerDraftState {
  return { content: '', attachments: [], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } };
}

/**
 * 纯函数草稿状态机。由 owner hook 驱动，单独导出便于单元测试覆盖跨页面保留语义，
 * 避免依赖 DOM 测试环境。
 */
export type ConversationComposerDraftAction =
  | { type: 'setContent'; content: string }
  | { type: 'setRole'; role: UserPromptRole | null }
  | { type: 'setAttachments'; attachments: AttachmentItem[] }
  | { type: 'setWorkspaceFiles'; workspaceFiles: ComposerWorkspaceFileRef[] }
  | { type: 'setQuotes'; quotes: ComposerQuote[] }
  | { type: 'selectDirect'; projectId: string; config: ConversationDirectConfigVm }
  | { type: 'changeWorkspace'; projectId: string | null }
  | { type: 'prefillForge'; content: string; forge: ConversationComposerForgeBinding }
  | { type: 'clearForge' }
  | { type: 'prefillRemoteTask'; content: string; remoteTask: ConversationComposerRemoteTaskBinding }
  | { type: 'clearRemoteTask' }
  | { type: 'enterScheduledTask' }
  | { type: 'setScheduledTaskConfig'; config: ScheduledTaskConfig }
  | { type: 'exitScheduledTask' }
  | { type: 'reset' };

export function conversationComposerDraftReducer(
  state: ConversationComposerDraftState,
  action: ConversationComposerDraftAction,
): ConversationComposerDraftState {
  switch (action.type) {
    case 'setContent':
      return state.content === action.content ? state : { ...state, content: action.content };
    case 'setRole':
      return { ...state, role: action.role };
    case 'setAttachments':
      return { ...state, attachments: action.attachments };
    case 'setWorkspaceFiles':
      return state.workspaceFiles === action.workspaceFiles
        ? state
        : { ...state, workspaceFiles: action.workspaceFiles };
    case 'setQuotes':
      return state.quotes === action.quotes ? state : { ...state, quotes: action.quotes };
    case 'selectDirect':
      return {
        ...state,
        directSelectionsByProject: new Map(state.directSelectionsByProject).set(action.projectId, action.config),
      };
    case 'changeWorkspace':
      // Each reference keeps its own projectId and resolves to that workspace's
      // absolute path, so switching the composer workspace must not drop them.
      return state;
    case 'prefillForge':
      if (state.submission.kind === 'remote-task') return state;
      // 工作流铸造 prepare：覆盖式草稿——正文预填源会话摘要 + 绑定 forge，
      // 清空附件/引用并回到 send 提交意图（一次只有一个来源声明）。
      return { content: action.content, attachments: [], workspaceFiles: [], quotes: [], forge: action.forge, submission: { kind: 'send' } };
    case 'clearForge':
      // 解除铸造绑定但保留正文：删 chip 后草稿降级为普通本地会话（发送不带 forgeSourceTaskId）。
      return state.forge === null ? state : { ...state, forge: null };
    case 'prefillRemoteTask':
      // Retain explicit Direct choices for each local workspace. Never replace an occupied draft.
      if (conversationComposerDraftOccupied(state)) return state;
      return { ...state, content: action.content, submission: { kind: 'remote-task', binding: action.remoteTask } };
    case 'clearRemoteTask':
      // 解除任务绑定但保留正文：删标记后降级为普通本地会话，不会领取任何任务。
      return state.submission.kind === 'remote-task' ? { ...state, submission: { kind: 'send' } } : state;
    case 'enterScheduledTask':
      // scheduled-task 与铸造绑定互斥：进入排程模式即本地解绑。
      return state.submission.kind !== 'send'
        ? state
        : { ...state, forge: null, submission: { kind: 'scheduled-task', config: null } };
    case 'setScheduledTaskConfig':
      if (state.submission.kind !== 'scheduled-task') return state;
      return { ...state, submission: { kind: 'scheduled-task', config: action.config } };
    case 'exitScheduledTask':
      return state.submission.kind !== 'scheduled-task'
        ? state
        : { ...state, submission: { kind: 'send' } };
    case 'reset':
      return createInitialConversationComposerDraft();
    default:
      return state;
  }
}

export interface ConversationComposerDraftContextValue {
  draft: ConversationComposerDraftState;
  setContent: (content: string) => void;
  setRole: (role: UserPromptRole | null) => void;
  setAttachments: (
    next: AttachmentItem[] | ((prev: AttachmentItem[]) => AttachmentItem[]),
  ) => void;
  setWorkspaceFiles: (next: ComposerWorkspaceFileRef[] | ((prev: ComposerWorkspaceFileRef[]) => ComposerWorkspaceFileRef[])) => void;
  setQuotes: (next: ComposerQuote[] | ((prev: ComposerQuote[]) => ComposerQuote[])) => void;
  selectDirect: (projectId: string, config: ConversationDirectConfigVm) => void;
  changeWorkspace: (projectId: string | null) => void;
  /// 会话「铸造为工作流」预填：写正文（源会话摘要）+ 绑定 forge，清空既有附件与引用。
  prefillForge: (content: string, forge: ConversationComposerForgeBinding) => void;
  /// 解除铸造绑定（保留正文）。
  clearForge: () => void;
  /// 需求管理「执行」只预填空草稿。
  prefillRemoteTask: (content: string, remoteTask: ConversationComposerRemoteTaskBinding) => void;
  /// 解除远程任务绑定（保留正文）。
  clearRemoteTask: () => void;
  enterScheduledTask: () => void;
  setScheduledTaskConfig: (config: ScheduledTaskConfig) => void;
  exitScheduledTask: () => void;
  reset: () => void;
}

export interface ConversationComposerDraftBoundaryHandle {
  occupied: boolean;
  remoteTask: ConversationComposerRemoteTaskBinding | null;
  reset: () => void;
  changeWorkspace: (projectId: string | null) => void;
  /// 会话页「铸造为工作流」入口在 boundary 外触发预填（入口在 run header，composer 在 home）。
  prefillForge: (content: string, forge: ConversationComposerForgeBinding) => void;
  /// 需求管理「执行」在 boundary 外触发预填（入口在需求管理页，composer 在 home）。
  prefillRemoteTask: (content: string, remoteTask: ConversationComposerRemoteTaskBinding) => void;
}

const ConversationComposerDraftContext = createContext<ConversationComposerDraftContextValue | null>(null);

export function useConversationComposerDraft(): ConversationComposerDraftContextValue {
  const value = useContext(ConversationComposerDraftContext);
  if (!value) {
    throw new Error('useConversationComposerDraft must be used within ConversationComposerDraftProvider');
  }
  return value;
}

export const ConversationComposerDraftProvider = ConversationComposerDraftContext.Provider;

export function conversationComposerDraftOccupied(draft: ConversationComposerDraftState): boolean {
  return Boolean(draft.content || draft.role || draft.attachments.length || draft.workspaceFiles.length || draft.quotes.length
    || draft.forge || draft.submission.kind !== 'send');
}

export function createConversationComposerDraftBoundaryHandle(
  owner: ConversationComposerDraftContextValue,
): ConversationComposerDraftBoundaryHandle {
  return {
    occupied: conversationComposerDraftOccupied(owner.draft),
    remoteTask: owner.draft.submission.kind === 'remote-task' ? owner.draft.submission.binding : null,
    reset: owner.reset,
    changeWorkspace: owner.changeWorkspace,
    prefillForge: owner.prefillForge,
    prefillRemoteTask: owner.prefillRemoteTask,
  };
}

export function resetConversationComposerDraft(
  handle: ConversationComposerDraftBoundaryHandle | null | undefined,
) {
  handle?.reset();
}

/**
 * 管理首页 composer 草稿的 owner hook。由局部 boundary 调用一次，
 * 产生的 context value 通过 ConversationComposerDraftProvider 下发。
 * 草稿存活期独立于 ConversationComposer 的挂载/卸载，从而在离开
 * 会话主页再返回时保留正文与附件。
 */
export function useConversationComposerDraftOwner(): ConversationComposerDraftContextValue {
  const [draft, setDraft] = useState<ConversationComposerDraftState>(() => createInitialConversationComposerDraft());
  const latestAttachmentsRef = useRef<AttachmentItem[]>(draft.attachments);

  useEffect(() => {
    latestAttachmentsRef.current = draft.attachments;
  }, [draft.attachments]);

  useEffect(() => {
    return () => {
      revokeAttachmentPreviewUrls(latestAttachmentsRef.current);
    };
  }, []);

  const setRole = useCallback((role: UserPromptRole | null) => {
    setDraft(prev => conversationComposerDraftReducer(prev, { type: 'setRole', role }));
  }, []);
  const setContent = useCallback((content: string) => {
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'setContent', content }));
  }, []);

  const setAttachments = useCallback(
    (next: AttachmentItem[] | ((prev: AttachmentItem[]) => AttachmentItem[])) => {
      setDraft((prev) =>
        conversationComposerDraftReducer(prev, {
          type: 'setAttachments',
          attachments: typeof next === 'function' ? (next as (p: AttachmentItem[]) => AttachmentItem[])(prev.attachments) : next,
        }),
      );
    },
    [],
  );

  const setWorkspaceFiles = useCallback(
    (next: ComposerWorkspaceFileRef[] | ((prev: ComposerWorkspaceFileRef[]) => ComposerWorkspaceFileRef[])) => {
      setDraft((prev) =>
        conversationComposerDraftReducer(prev, {
          type: 'setWorkspaceFiles',
          workspaceFiles:
                        typeof next === 'function'
                          ? (next as (p: ComposerWorkspaceFileRef[]) => ComposerWorkspaceFileRef[])(prev.workspaceFiles)
                          : next,
        }),
      );
    },
    [],
  );

  const setQuotes = useCallback(
    (next: ComposerQuote[] | ((prev: ComposerQuote[]) => ComposerQuote[])) => {
      setDraft((prev) => conversationComposerDraftReducer(prev, {
        type: 'setQuotes',
        quotes: typeof next === 'function' ? next(prev.quotes) : next,
      }));
    },
    [],
  );

  const changeWorkspace = useCallback((projectId: string | null) => {
    setDraft(prev => conversationComposerDraftReducer(prev, {
      type: 'changeWorkspace',
      projectId,
    }));
  }, []);

  const selectDirect = useCallback((projectId: string, config: ConversationDirectConfigVm) => {
    setDraft(prev => conversationComposerDraftReducer(prev, { type: 'selectDirect', projectId, config }));
  }, []);

  const prefillForge = useCallback(
    (content: string, forge: ConversationComposerForgeBinding) => {
      setDraft((prev) => {
        if (prev.submission.kind === 'remote-task') return prev;
        revokeAttachmentPreviewUrls(prev.attachments);
        return conversationComposerDraftReducer(prev, { type: 'prefillForge', content, forge });
      });
    },
    [],
  );

  const clearForge = useCallback(() => {
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'clearForge' }));
  }, []);

  const prefillRemoteTask = useCallback(
    (content: string, remoteTask: ConversationComposerRemoteTaskBinding) => {
      setDraft(prev => conversationComposerDraftReducer(prev, { type: 'prefillRemoteTask', content, remoteTask }));
    },
    [],
  );

  const clearRemoteTask = useCallback(() => {
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'clearRemoteTask' }));
  }, []);

  const enterScheduledTask = useCallback(() => {
    setDraft(prev => conversationComposerDraftReducer(prev, { type: 'enterScheduledTask' }));
  }, []);

  const setScheduledTaskConfig = useCallback((config: ScheduledTaskConfig) => {
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'setScheduledTaskConfig', config }));
  }, []);

  const exitScheduledTask = useCallback(() => {
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'exitScheduledTask' }));
  }, []);

  const reset = useCallback(() => {
    setDraft((prev) => {
      revokeAttachmentPreviewUrls(prev.attachments);
      return conversationComposerDraftReducer(prev, { type: 'reset' });
    });
  }, []);

  return useMemo(
    () => ({
      draft,
      setContent,
      setRole,
      setAttachments,
      setWorkspaceFiles,
      setQuotes,
      selectDirect,
      changeWorkspace,
      prefillForge,
      clearForge,
      prefillRemoteTask,
      clearRemoteTask,
      enterScheduledTask,
      setScheduledTaskConfig,
      exitScheduledTask,
      reset,
    }),
    [draft, setContent, setRole, setAttachments, setWorkspaceFiles, setQuotes, selectDirect, changeWorkspace, prefillForge, clearForge, prefillRemoteTask, clearRemoteTask, enterScheduledTask, setScheduledTaskConfig, exitScheduledTask, reset],
  );
}
