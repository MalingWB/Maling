import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { revokeAttachmentPreviewUrls, type AttachmentItem } from './attachment-service';
import type { ConversationDirectConfigVm, ForgeSourceItemVm, RemoteTaskAttachmentVm, ScheduledTaskConfig } from '@/types';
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
 * 远程任务「点击执行」的 prepare 绑定（claim-at-send）。
 *
 * 点远程任务执行按钮时**只读取**需求正文（get_remote_task_requirement，任务仍 queued），写入 draft
 * 预填 composer，同时记下这份绑定；composer 复用本地『+』页（选模型/模式 → 发送）。发送时若 draft 仍带
 * 这份绑定，则走 `start_remote_conversation_run`（claim+start + 复用本地发送链 + 叠加远程簿记），
 * 否则走本地 `create_conversation_run`。删 chip 只清这份绑定、不触碰服务端（任务仍 queued，可再次点执行）。
 * 草稿 reset（发送成功）即清掉绑定，无需各 reset 点单独清理——这是把远程绑定纳入 draft 生命周期的根本收益。
 */
export interface ConversationComposerRemoteBinding {
  /// 来源标识（`desktop_remote_task_source` 指针取值，如 "multica"）——通用层路由键。
  source: string;
  /// 预填时的远端连接代次；发送不能以当时的活动连接覆盖它。
  bindingGeneration: number;
  /// 远程任务 id（start_remote_conversation_run 寻址）。
  remoteTaskId: string;
  /// 用户选卡时的 issue 身份；直接任务显式为 null，发送时不可从最新 pending 反推。
  expectedIssueId: string | null;
  /// Original live summary scope captured by the board click (not a later settings read).
  expectedRuntimeId?: string;
  /// 远程工作空间 id（start_remote_conversation_run 寻址）。
  workspaceId: string;
  /// 任务标题，仅用于 composer 绑定 chip 的展示（不参与发送寻址）。
  title: string;
  /// 原始附件元数据不随排除而删除，文件由后端在发送时按 ID 筛选后下载。
  attachments: readonly RemoteTaskAttachmentVm[];
  excludedAttachmentIds: string[];
}

/**
 * 工作流铸造（入口 A）的「预填 + 发送时组装」绑定（claim-at-send，与远程任务绑定同构）。
 *
 * 会话里点「铸造为工作流」只读取源会话摘要预填 composer 并记下这份绑定；发送时若草稿
 * 仍带绑定，则以 forgeSourceTaskId 走 create_conversation_run——后端固定 workflow-forge
 * 角色、注入源会话隐藏材料并标记 origin=Forge。删 chip 只清绑定、正文保留，草稿降级为
 * 普通本地会话。与远程绑定互斥（一次只有一个来源声明）。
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

export interface ConversationComposerDraftState {
  content: string;
  role?: UserPromptRole | null;
  attachments: AttachmentItem[];
  workspaceFiles: ComposerWorkspaceFileRef[];
  quotes: ComposerQuote[];
  /// 当前 prepare 中的远程任务绑定（null = 普通本地新建会话，走 create_conversation_run）。
  remote: ConversationComposerRemoteBinding | null;
  /// 当前工作流铸造绑定（null = 非铸造草稿）。与远程绑定互斥。
  forge: ConversationComposerForgeBinding | null;
  /// 本草稿在各工作空间显式选择的 Direct 配置，随草稿清理。
  directSelectionsByProject?: ReadonlyMap<string, ConversationDirectConfigVm>;
  /// 提交意图：普通发送，或从 composer 直接创建 scheduled task。与远程绑定互斥（见 prefill / enterScheduledTask）。
  submission:
    | { kind: 'send' }
    | { kind: 'scheduled-task'; config: ScheduledTaskConfig | null };
}

export function createInitialConversationComposerDraft(): ConversationComposerDraftState {
  return { content: '', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } };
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
  | { type: 'prefill'; content: string; remote: Omit<ConversationComposerRemoteBinding, 'excludedAttachmentIds'> }
  | { type: 'setRemoteAttachmentExcluded'; binding: ConversationComposerRemoteBinding; id: string; excluded: boolean }
  | { type: 'clearRemote' }
  | { type: 'prefillForge'; content: string; forge: ConversationComposerForgeBinding }
  | { type: 'clearForge' }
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
    case 'prefill':
      // 远程任务 prepare：覆盖式新草稿——正文预填 + 绑定 remote + 清空附件、工作区文件引用与引用片段，
      // 并回到 send 提交意图（scheduled-task 与远程绑定是互斥的提交意图，prefill 即声明本草稿为远程执行草稿；
      // 远程任务在远程工作空间执行，本地工作区文件引用与引用片段不适用）。远程与铸造绑定互斥，一并清除。
      return { content: action.content, attachments: [], workspaceFiles: [], quotes: [], remote: { ...action.remote, excludedAttachmentIds: [] }, forge: null, submission: { kind: 'send' } };
    case 'setRemoteAttachmentExcluded': {
      const remote = state.remote;
      // A new prefill of the same task can contain the same IDs. An old undo belongs
      // only to the binding snapshot from which its button was rendered.
      if (remote !== action.binding || !remote.attachments.some(({ id }) => id === action.id)) return state;
      const ids = remote.excludedAttachmentIds;
      if (ids.includes(action.id) === action.excluded) return state;
      const excludedAttachmentIds = action.excluded ? [...ids, action.id] : ids.filter((id) => id !== action.id);
      return { ...state, remote: { ...remote, excludedAttachmentIds } };
    }
    case 'clearRemote':
      // 解除远程绑定但保留正文与附件：用户删掉绑定 chip 后，草稿降级为普通本地会话（发送走 create_conversation_run）。
      return state.remote === null ? state : { ...state, remote: null };
    case 'prefillForge':
      // 工作流铸造 prepare：与远程 prefill 同构的覆盖式草稿——正文预填源会话摘要 + 绑定 forge，
      // 清空附件/引用并回到 send 提交意图（一次只有一个来源声明）。
      return { content: action.content, attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: action.forge, submission: { kind: 'send' } };
    case 'clearForge':
      // 解除铸造绑定但保留正文：删 chip 后草稿降级为普通本地会话（发送不带 forgeSourceTaskId）。
      return state.forge === null ? state : { ...state, forge: null };
    case 'enterScheduledTask':
      // scheduled-task 与远程/铸造绑定互斥：进入排程模式即本地解绑（远程任务仍在服务端 queued，可再次点执行）。
      return state.submission.kind === 'scheduled-task'
        ? state
        : { ...state, remote: null, forge: null, submission: { kind: 'scheduled-task', config: null } };
    case 'setScheduledTaskConfig':
      return { ...state, submission: { kind: 'scheduled-task', config: action.config } };
    case 'exitScheduledTask':
      return state.submission.kind === 'send'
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
  sendingRemote: ConversationComposerRemoteBinding | null;
  beginRemoteSend: (binding: ConversationComposerRemoteBinding) => boolean;
  finishRemoteSend: (binding: ConversationComposerRemoteBinding) => void;
  detachSendingRemote: () => void;
  setContent: (content: string) => void;
  setRole: (role: UserPromptRole | null) => void;
  setAttachments: (
    next: AttachmentItem[] | ((prev: AttachmentItem[]) => AttachmentItem[]),
  ) => void;
  setWorkspaceFiles: (next: ComposerWorkspaceFileRef[] | ((prev: ComposerWorkspaceFileRef[]) => ComposerWorkspaceFileRef[])) => void;
  setQuotes: (next: ComposerQuote[] | ((prev: ComposerQuote[]) => ComposerQuote[])) => void;
  selectDirect: (projectId: string, config: ConversationDirectConfigVm) => void;
  changeWorkspace: (projectId: string | null) => void;
  /// 远程任务点击执行后预填：写正文 + 绑定 remote，清空既有附件与工作区文件引用。仅在 draft boundary 内可用。
  prefill: (content: string, remote: Omit<ConversationComposerRemoteBinding, 'excludedAttachmentIds'>) => void;
  setRemoteAttachmentExcluded: (binding: ConversationComposerRemoteBinding, id: string, excluded: boolean) => void;
  /// 解除远程绑定（保留正文与附件）。claim-at-send 下删 chip 纯属本地解绑——任务未被领取（仍 queued），无需通知服务端。
  clearRemote: () => void;
  /// 会话「铸造为工作流」预填：写正文（源会话摘要）+ 绑定 forge，清空既有附件与引用。
  prefillForge: (content: string, forge: ConversationComposerForgeBinding) => void;
  /// 解除铸造绑定（保留正文）。
  clearForge: () => void;
  enterScheduledTask: () => void;
  setScheduledTaskConfig: (config: ScheduledTaskConfig) => void;
  exitScheduledTask: () => void;
  reset: (expectedRemote?: ConversationComposerRemoteBinding) => void;
}

export interface ConversationComposerDraftBoundaryHandle {
  occupied: boolean;
  detachSendingRemote: () => void;
  remote: ConversationComposerRemoteBinding | null;
  prefill: ConversationComposerDraftContextValue['prefill'];
  reset: (expectedRemote?: ConversationComposerRemoteBinding) => void;
  changeWorkspace: (projectId: string | null) => void;
  /// 会话页「铸造为工作流」入口在 boundary 外触发预填（入口在 run header，composer 在 home）。
  prefillForge: (content: string, forge: ConversationComposerForgeBinding) => void;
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
    || draft.remote || draft.forge || draft.submission.kind !== 'send');
}

export function createConversationComposerDraftBoundaryHandle(
  owner: ConversationComposerDraftContextValue,
): ConversationComposerDraftBoundaryHandle {
  return {
    occupied: conversationComposerDraftOccupied(owner.draft),
    detachSendingRemote: owner.detachSendingRemote,
    remote: owner.draft.remote,
    prefill: owner.prefill,
    reset: owner.reset,
    changeWorkspace: owner.changeWorkspace,
    prefillForge: owner.prefillForge,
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
  // This slot belongs to the boundary, not the mounted textarea. Claim synchronously before preflight;
  // the state projection disables controls and the identity check keeps a late T1 from unlocking T2.
  const sendingRemoteRef = useRef<ConversationComposerRemoteBinding | null>(null);
  const [sendingRemote, setSendingRemote] = useState<ConversationComposerRemoteBinding | null>(null);
  const beginRemoteSend = useCallback((binding: ConversationComposerRemoteBinding) => {
    if (sendingRemoteRef.current === binding) return false;
    sendingRemoteRef.current = binding;
    setSendingRemote(binding);
    return true;
  }, []);
  const finishRemoteSend = useCallback((binding: ConversationComposerRemoteBinding) => {
    if (sendingRemoteRef.current !== binding) return;
    sendingRemoteRef.current = null;
    setSendingRemote(null);
  }, []);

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

  const prefill = useCallback(
    (content: string, remote: Omit<ConversationComposerRemoteBinding, 'excludedAttachmentIds'>) => {
      setDraft((prev) => {
        // 覆盖式预填：释放上一份附件的预览 URL（与 reset 一致），再写入新草稿 + remote 绑定。
        revokeAttachmentPreviewUrls(prev.attachments);
        return conversationComposerDraftReducer(prev, { type: 'prefill', content, remote });
      });
    },
    [],
  );

  const prefillForge = useCallback(
    (content: string, forge: ConversationComposerForgeBinding) => {
      setDraft((prev) => {
        // 覆盖式预填：释放上一份附件的预览 URL（与 prefill/reset 一致）。
        revokeAttachmentPreviewUrls(prev.attachments);
        return conversationComposerDraftReducer(prev, { type: 'prefillForge', content, forge });
      });
    },
    [],
  );

  const clearForge = useCallback(() => {
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'clearForge' }));
  }, []);

  const enterScheduledTask = useCallback(() => {
    const pending = sendingRemoteRef.current;
    setDraft(prev => pending && prev.remote === pending ? prev : conversationComposerDraftReducer(prev, { type: 'enterScheduledTask' }));
  }, []);

  const setScheduledTaskConfig = useCallback((config: ScheduledTaskConfig) => {
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'setScheduledTaskConfig', config }));
  }, []);

  const exitScheduledTask = useCallback(() => {
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'exitScheduledTask' }));
  }, []);

  const reset = useCallback((expectedRemote?: ConversationComposerRemoteBinding) => {
    setDraft((prev) => {
      if (expectedRemote && prev.remote !== expectedRemote) return prev;
      revokeAttachmentPreviewUrls(prev.attachments);
      return conversationComposerDraftReducer(prev, { type: 'reset' });
    });
  }, []);

  const detachSendingRemote = useCallback(() => {
    if (sendingRemoteRef.current) reset(sendingRemoteRef.current);
  }, [reset]);

  const setRemoteAttachmentExcluded = useCallback((binding: ConversationComposerRemoteBinding, id: string, excluded: boolean) => {
    if (sendingRemoteRef.current === binding) return;
    setDraft((prev) => conversationComposerDraftReducer(prev, { type: 'setRemoteAttachmentExcluded', binding, id, excluded }));
  }, []);

  const clearRemote = useCallback(() => {
    const pending = sendingRemoteRef.current;
    setDraft(prev => pending && prev.remote === pending ? prev : conversationComposerDraftReducer(prev, { type: 'clearRemote' }));
  }, []);

  return useMemo(
    () => ({
      draft,
      sendingRemote, beginRemoteSend, finishRemoteSend, detachSendingRemote,
      setContent,
      setRole,
      setAttachments,
      setWorkspaceFiles,
      setQuotes,
      selectDirect,
      changeWorkspace,
      prefill,
      setRemoteAttachmentExcluded,
      clearRemote,
      prefillForge,
      clearForge,
      enterScheduledTask,
      setScheduledTaskConfig,
      exitScheduledTask,
      reset,
    }),
    [draft, sendingRemote, beginRemoteSend, finishRemoteSend, detachSendingRemote, setContent, setRole, setAttachments, setWorkspaceFiles, setQuotes, selectDirect, changeWorkspace, prefill, setRemoteAttachmentExcluded, clearRemote, prefillForge, clearForge, enterScheduledTask, setScheduledTaskConfig, exitScheduledTask, reset],
  );
}
