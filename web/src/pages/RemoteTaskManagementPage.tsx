import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, ExternalLink, Folders, Globe, ListFilter, Loader2, RotateCw, Search, Settings, User, Wifi, WifiOff } from 'lucide-react';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { Page, PageHeader } from '@/components/PageScaffold';
import { RemoteTaskBoard, hasActiveTask } from '@/components/conversation/RemoteTaskBoard';
import { MulticaConnectDialog } from '@/components/conversation/MulticaConnectDialog';
import { MulticaConnectionSettingsDialog } from '@/components/conversation/MulticaConnectionSettingsDialog';
import { cn } from '@/lib/utils';
import { useConversationComposerDraft } from '@/lib/conversation-composer-draft';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import { isRemoteTaskSource, REMOTE_TASK_SOURCES, remoteTaskSourceLabel, type RemoteTaskSource } from '@/lib/remote-sources';
import {
  getMulticaSettings,
  getRemoteIssueBoard,
  getRemoteTaskRequirement,
  openExternalUrl,
  removeRemoteCompletedIssueTasks,
  removeRemoteCompletedTask,
  requestMulticaWorkspaceSync,
  rerunRemoteTask,
  setActiveMulticaWorkspace,
  subscribeRemoteSourceSettingsUpdates,
  subscribeRemoteTaskUpdates,
} from '@/api';
import { displayAppError } from '@/i18n';
import type {
  MulticaSettingsVm,
  RemoteIssueBoardVm,
  RemoteIssueVm,
  RemoteTaskVm,
  RemoteWorkspaceBoardVm,
} from '@/types';

/**
 * issue 类型过滤（story dev/test 拆分）：`all` = 不过滤；`dev`/`test` = 仅该类型。
 *
 * `bug`/`general` 只在「全部」出现——三档贴合本次拆分场景（开发/测试两条主线），
 * 不为闭集枚举铺全量过滤 UI；后续需要再扩一档，成本为零。
 * 纯客户端过滤已加载列表（O(n)，无新请求）：multica 已确认无需 `?kind=` 服务端过滤。
 * issue 卡看板化后按 `card.kind` 过滤（后端聚合：优先 active/queued task 的 kind）。
 * 瞬时 UI 状态（useState），不持久化（ui-interaction §7：不记忆临时业务输入）。
 */
const ISSUE_KIND_FILTERS = ['all', 'dev', 'test'] as const;
type IssueKindFilter = (typeof ISSUE_KIND_FILTERS)[number];

const REMOTE_TASK_REFRESH_INTERVAL_MS = 10_000;
// 系统可能连续发送 focus / visibilitychange；与相邻 tick 合并，第一次唤醒不等待。
const BOARD_WAKE_COALESCE_MS = 1_000;

/// 空间无移出记录时的稳定空集引用（memo deps 不因每次渲染的新 Set 失稳）。
const EMPTY_REMOVED_IDS: ReadonlySet<string> = new Set();

/// 纯函数：按类型过滤 issue 卡（接口层可单测）。`all` 原样返回；dev/test 仅保留
/// `card.kind` 匹配的卡。未知/缺失 kind 只在「全部」出现——旧 server 不发类型字段时
/// 所有卡都是 `null`，此时选开发/测试会把卡**全部过滤掉**（6 列皆空）。这是版本解耦下的
/// 既定行为（默认「全部」故不影响用户），不是遗漏：类型过滤的前提就是拿到了类型字段。
export function filterCardsByIssueKind(cards: RemoteIssueVm[], filter: IssueKindFilter): RemoteIssueVm[] {
  if (filter === 'all') return cards;
  return cards.filter((card) => card.kind === filter);
}

/// 纯函数：按检索词过滤 issue 卡——大小写不敏感子串匹配 issue 标题 / issue key / 卡内
/// 任一 task 标题（任务名仍可检索）。query trim 后为空 = 不过滤（原样引用返回，与
/// `filterCardsByIssueKind` 的 `all` 同约定）。纯客户端过滤（O(n·m)，n = 卡数、m = 卡内
/// task 数，均 small；人频按键单次执行），无新请求。导出供单测固化匹配语义。
export function filterCardsBySearch(cards: RemoteIssueVm[], query: string): RemoteIssueVm[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return cards;
  return cards.filter(
    (card) =>
      card.title.toLowerCase().includes(needle)
      || (card.issueKey ?? '').toLowerCase().includes(needle)
      || card.tasks.some((task) => task.title.toLowerCase().includes(needle)),
  );
}

/// 纯函数：快照合并（设计 §3.5-4 同步失败保留语义）：新板到达时，本轮缺席（同步失败）
/// 且**仍绑定**（`next.workspaces`，绑定集每轮从配置现读、恒新鲜）的 workspace 沿用上一轮
/// 成功快照——不降级、不淘汰、不跳列；返回 retainedWorkspaceIds = 发生保留的空间 id 列表
/// （提示「状态同步暂不可用」按选定空间消费，不做成全局标志）。已解绑/换址空间的旧板整表
/// 退场：不复活、不标记保留——否则降级提示永远关不掉。断开连接（connected=false）与
/// PAT 失效（authInvalidated，M5-dg：数据不可能再新鲜）时整表替换、不保留旧板。导出供单测固化合并不变量。
export function mergeBoardSnapshot(
  previous: RemoteIssueBoardVm | null,
  next: RemoteIssueBoardVm,
): { board: RemoteIssueBoardVm; retainedWorkspaceIds: string[] } {
  if (!next.connected || next.authInvalidated) {
    return { board: next, retainedWorkspaceIds: [] };
  }
  const boardsByWorkspace: Record<string, RemoteWorkspaceBoardVm> = Object.fromEntries(
    Object.entries(next.boardsByWorkspace).filter(([, board]) => board.syncComplete),
  );
  const boundIds = new Set(next.workspaces.map((workspace) => workspace.id));
  const retainedWorkspaceIds: string[] = [];
  for (const [workspaceId, prevBoard] of Object.entries(previous?.bindingGeneration === next.bindingGeneration ? previous.boardsByWorkspace : {})) {
    if (boundIds.has(workspaceId) && !boardsByWorkspace[workspaceId]) {
      boardsByWorkspace[workspaceId] = prevBoard;
      retainedWorkspaceIds.push(workspaceId);
    }
  }
  return { board: { ...next, boardsByWorkspace }, retainedWorkspaceIds };
}

type BoardIdentity = Pick<RemoteIssueBoardVm, 'bindingGeneration' | 'workspaces' | 'lastActiveWorkspaceId' | 'connected'>;

function selectBoardWorkspace(identity: BoardIdentity, desired: string | null) {
  return identity.workspaces.find(w => w.id === desired)?.id
    ?? identity.workspaces.find(w => w.id === identity.lastActiveWorkspaceId)?.id ?? identity.workspaces[0]?.id ?? null;
}

function authorizedBoards(boards: RemoteIssueBoardVm['boardsByWorkspace'], identity: BoardIdentity) {
  const allowed = new Set(identity.workspaces.map(w => w.id));
  return Object.fromEntries(Object.entries(boards).filter(([id]) => identity.connected && allowed.has(id)));
}

interface CompletedIssueRemoval {
  bindingGeneration: number;
  workspaceId: string;
  issueId: string;
  taskIds: ReadonlySet<string>;
}

// A whole card can disappear locally only if all of its current rows were deleted.
// With partial overlap, keep the card visible until Rust rebuilds its title, kind,
// badges and ordering from the surviving tasks and authoritative issue metadata.
function reconcileCompletedRemoval(board: RemoteIssueBoardVm, removal: CompletedIssueRemoval) {
  const workspace = board.boardsByWorkspace[removal.workspaceId];
  const card = workspace?.issues.find(c => c.issueId === removal.issueId);
  if (board.bindingGeneration !== removal.bindingGeneration || !card) return { board, partial: false };
  const matched = card.tasks.filter(task => removal.taskIds.has(task.id)
    && (task.status === 'completed' || task.status === 'failed')).length;
  if (matched !== card.tasks.length || !matched) return { board, partial: matched > 0 };
  return { board: { ...board, boardsByWorkspace: { ...board.boardsByWorkspace,
    [removal.workspaceId]: { ...workspace, issues: workspace.issues.filter(c => c !== card) },
  } }, partial: false };
}

interface BoardFlight {
  pending: boolean;
  promise: Promise<void>;
  // Only confirmations that arrived while this particular read was in flight.
  completedRemovals?: CompletedIssueRemoval[];
}

interface RemoteTaskManagementPageProps {
  /// 直达指定远程/本地 run 的会话页（复用本地侧栏 onSelectRun 同路径）。
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
  /// 远程任务「点击执行」claim 后进入会话准备页（落 conversation-home，预选最近活跃本地工作区）。
  onPrepareRemoteTask: () => void;
}

/**
 * 远程任务管理页（容器）——会话模式专用整页（issue 锚看板）。
 *
 * 页头与定时任务/运行模式管理页同构：`variant="integrated"` + icon + 标题，无 actions/副标题。
 * 来源/工作空间/账号/刷新等 multica 专属控件统一下沉到底部工具条，且仅在 `source === 'multica'`
 * 且已连接时渲染——工作空间与 PAT 账号都是 multica 专属概念，未来接入其他来源未必有；source 门控
 * 让本页前向兼容（新来源只需在自己的 body 分支自绘控件，不污染 multica 路径）。
 *
 * 数据流（设计 §7.3）：`getRemoteIssueBoard()` 单次取数；10s tick、窗口唤醒、手动刷新、
 * `remote-tasks-updated` 事件都走同一 single-flight 刷新（in-flight + pending 合并，
 * generation 拒绝迟到响应）。成功快照经 `mergeBoardSnapshot` 整表合并；某 workspace
 * 本轮同步失败 → 保留上一轮成功快照 + 「状态同步暂不可用」提示；冷启动即失败 →
 * 错误 + 重试入口（不出半成品看板）。
 */
export function RemoteTaskManagementPage({
  onSelectRun,
  onPrepareRemoteTask,
}: RemoteTaskManagementPageProps) {
  const { t } = useTranslation();
  const readOnly = useReadOnlyExperience();
  const composerDraft = useConversationComposerDraft();
  const [vm, setVm] = useState<RemoteIssueBoardVm | null>(null);
  const [settingsVm, setSettingsVm] = useState<MulticaSettingsVm | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [boardError, setBoardError] = useState<string | null>(null);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  // 本轮发生「同步失败保留快照」的空间 id 集合（设计 §3.5-4）：提示按选定空间派生
  // （`syncDegraded`，见 effectiveWorkspaceId 之后），不做全局标志——他空间保留快照不该
  // 把当前新鲜视图误标为「暂不可用」。整轮 fetch 失败时所有已知空间都算保留。
  const [retainedWorkspaceIds, setRetainedWorkspaceIds] = useState<ReadonlySet<string>>(new Set());
  // 连接弹窗（M5-ay）：null=关闭；'connect'=连接按钮入口（纯确认后连接）；'settings'=设置
  // icon 入口（地址设置，只保存不连接）。两弹窗互斥单飞行（同一时刻至多一个连接流程）。
  const [connectionDialog, setConnectionDialog] = useState<'connect' | 'settings' | null>(null);
  const [source, setSource] = useState<RemoteTaskSource>('multica');
  const [issueKindFilter, setIssueKindFilter] = useState<IssueKindFilter>('all');
  // 卡片/任务检索：与类型筛选同层的纯客户端过滤，见 `filterCardsBySearch`。
  // 瞬时 UI 状态（useState），不持久化（ui-interaction §7：不记忆临时业务输入）。
  const [searchQuery, setSearchQuery] = useState('');
  const [selectedWorkspaceId, setSelectedWorkspaceId] = useState<string | null>(null);
  const [workspacePickerOpen, setWorkspacePickerOpen] = useState(false);
  // 按 workspace 分桶的视图隐藏层（含 active 的 issue 卡 / direct task 行）。全终态 issue
  // 卡不记入此层：仅与已删除 task IDs 对齐，不能隐藏后续出现在同一 issue 下的新行。
  // 含 active 卡与 pending/running 行每次从服务端/内存重建，视图过滤即全部语义。「刷新即恢复」
  // 按空间生效：仅本轮出新鲜板的空间清空其隐藏集——保留旧快照的空间数据未更新，被移出的卡
  // 不从旧快照复活（否则读作「移出不生效」）。瞬时 UI 状态，不持久化（ui-interaction §7）。
  const [removedByWorkspace, setRemovedByWorkspace] = useState<Record<string, ReadonlySet<string>>>({});
  const mountRef = useRef(true);
  // One flight per requested workspace. Switching does not queue behind another workspace;
  // only the current selection generation can publish data, errors or loading state.
  const desired = useRef<string | null>(null);
  const selectionGeneration = useRef(0);
  const flights = useRef(new Map<string | null, BoardFlight>());
  const vmRef = useRef<RemoteIssueBoardVm | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const binding = useRef<number | null>(null);
  // Settings and board commands both capture local identities before board HTTP. Order their
  // observations by request start, not completion; cards are never membership authority.
  const readSequence = useRef(0);
  const membership = useRef<{ order: number; identity: BoardIdentity } | null>(null);
  const hiddenBoardDemand = useRef<'none' | 'sample' | 'invalidate'>('none');
  const hiddenSettingsDirty = useRef(false);
  const settingsGeneration = useRef(0);
  const refreshBoard = useCallback(function refreshBoard(invalidate = true): Promise<void> {
    if (document.visibilityState !== 'visible') {
      if (invalidate) hiddenBoardDemand.current = 'invalidate';
      return Promise.resolve();
    }
    const id = desired.current;
    const existing = flights.current.get(id);
    if (existing) {
      if (invalidate) existing.pending = true;
      return existing.promise;
    }
    const generation = selectionGeneration.current;
    const order = ++readSequence.current;
    const current = () => mountRef.current && generation === selectionGeneration.current;
    setRefreshing(true);
    const flight: BoardFlight = { pending: false, promise: Promise.resolve() };
    flights.current.set(id, flight);
    flight.promise = getRemoteIssueBoard(id).then(response => {
      const next = { ...response };
      if (!current()) return;
      if (binding.current !== null && next.bindingGeneration < binding.current) {
        if (!vmRef.current) flight.pending = true;
        return;
      }
      setBoardError(null);
      if (binding.current !== null && binding.current !== next.bindingGeneration) {
        setSettingsVm(null);
        setError(null);
        setBusyKey(null);
      }
      binding.current = next.bindingGeneration;
      const known = membership.current;
      if (known && known.order > order && known.identity.bindingGeneration === next.bindingGeneration) {
        Object.assign(next, known.identity);
        next.boardsByWorkspace = authorizedBoards(next.boardsByWorkspace, known.identity);
      } else {
        const { bindingGeneration, workspaces, lastActiveWorkspaceId, connected } = next;
        membership.current = { order, identity: { bindingGeneration, workspaces, lastActiveWorkspaceId, connected } };
      }
      const active = selectBoardWorkspace(next, id);
      const previous = vmRef.current;
      const merged = mergeBoardSnapshot(previous, next);
      for (const removal of flight.completedRemovals ?? []) {
        const result = reconcileCompletedRemoval(merged.board, removal);
        merged.board = result.board;
        if (result.partial) flight.pending = true;
      }
      vmRef.current = merged.board;
      setVm(merged.board);
      setRetainedWorkspaceIds(new Set(merged.retainedWorkspaceIds));
      setRemovedByWorkspace(prev => Object.fromEntries(Object.entries(prev).filter(([key]) =>
        previous?.bindingGeneration === next.bindingGeneration && next.connected && !next.authInvalidated
        && next.workspaces.some(w => w.id === key) && !next.boardsByWorkspace[key]?.syncComplete,
      )));
      desired.current = active;
      setSelectedWorkspaceId(active);
      // An explicitly requested workspace was unbound. Its response contains identities only;
      // the newly selected fallback must be read under its own ID.
      if (next.connected && !next.authInvalidated && id && active && active !== id) {
        ++selectionGeneration.current;
        setLoading(true);
        void refreshBoard();
      }
    }).catch(err => {
      if (!current()) return;
      if (id && vmRef.current?.boardsByWorkspace[id]) {
        setRetainedWorkspaceIds(prev => new Set([...prev, id]));
      } else {
        setBoardError(displayAppError(t, err));
      }
    }).finally(() => {
      if (flights.current.get(id) !== flight) return;
      flights.current.delete(id);
      if (mountRef.current && flight.pending && (current() || desired.current === id)) {
        if (document.visibilityState === 'visible') return refreshBoard(false);
        hiddenBoardDemand.current = 'invalidate';
      }
      if (current()) { setLoading(false); setRefreshing(false); }
    });
    return flight.promise;
  }, [t]);

  const fetchSettings = useCallback(async (invalidation = false) => {
    const order = ++readSequence.current;
    const gen = ++settingsGeneration.current;
    try {
      const next = await getMulticaSettings();
      if (!mountRef.current || gen !== settingsGeneration.current || (binding.current !== null && next.bindingGeneration < binding.current)) return;
      const replacement = binding.current !== null && binding.current !== next.bindingGeneration;
      binding.current = next.bindingGeneration;
      const identity: BoardIdentity = { bindingGeneration: next.bindingGeneration, connected: next.connected, workspaces: next.workspaces, lastActiveWorkspaceId: next.activeWorkspaceId };
      if (replacement || !membership.current || order > membership.current.order) {
        membership.current = { order, identity };
        const previous = vmRef.current;
        if (previous || invalidation) {
          const projected: RemoteIssueBoardVm = {
            source: previous?.source ?? 'multica', ...identity,
            authInvalidated: !replacement && (previous?.authInvalidated ?? false),
            boardsByWorkspace: authorizedBoards(replacement ? {} : previous?.boardsByWorkspace ?? {}, identity),
          };
          vmRef.current = projected;
          setVm(projected);
          const allowed = new Set(identity.workspaces.map(w => w.id));
          setRemovedByWorkspace(prev => Object.fromEntries(Object.entries(prev).filter(([id]) => !replacement && allowed.has(id))));
          setRetainedWorkspaceIds(prev => new Set([...prev].filter(id => !replacement && allowed.has(id))));
        }
        const active = identity.connected ? selectBoardWorkspace(identity, desired.current) : null;
        if (replacement || (invalidation && active !== desired.current)) {
          ++selectionGeneration.current;
          if (replacement) flights.current.clear();
          desired.current = active;
          setSelectedWorkspaceId(active);
          setBoardError(null);
          setBusyKey(null);
          setError(null);
          setLoading(active !== null);
          setRefreshing(active !== null);
          if (active !== null) void refreshBoard();
        }
      }
      setSettingsVm(next);
    } catch (err) {
      if (mountRef.current && gen === settingsGeneration.current) setError(displayAppError(t, err));
    }
  }, [t, refreshBoard]);

  const handleManualRefresh = useCallback(() => {
    setError(null);
    setBoardError(null);
    void refreshBoard();
  }, [refreshBoard]);
  const refreshConnection = useCallback(() => {
    if (document.visibilityState !== 'visible') {
      hiddenSettingsDirty.current = true;
      return refreshBoard();
    }
    // No board read for known empty membership; discovery starts the new explicit scope.
    const board = desired.current || !vmRef.current || flights.current.has(null)
      ? refreshBoard() : Promise.resolve();
    void fetchSettings(true);
    return board;
  }, [fetchSettings, refreshBoard]);

  useEventDrivenRefresh(() => { void refreshBoard(); }, [subscribeRemoteTaskUpdates]);
  useEventDrivenRefresh(() => { void refreshConnection(); }, [subscribeRemoteSourceSettingsUpdates]);
  useEffect(() => {
    mountRef.current = true;
    const initialize = () => {
      if (document.visibilityState !== 'visible') {
        const previous = vmRef.current;
        if (previous?.connected && !previous.authInvalidated && previous.workspaces.length && hiddenBoardDemand.current === 'none') hiddenBoardDemand.current = 'sample';
        return;
      }
      if (hiddenSettingsDirty.current) {
        hiddenSettingsDirty.current = false;
        hiddenBoardDemand.current = 'none';
        void refreshConnection();
        return;
      }
      if (settingsGeneration.current === 0) void fetchSettings();
      if (hiddenBoardDemand.current !== 'none' || !vmRef.current) {
        const invalidate = hiddenBoardDemand.current === 'invalidate';
        hiddenBoardDemand.current = 'none';
        void refreshBoard(invalidate);
      }
    };
    initialize();
    document.addEventListener('visibilitychange', initialize);
    return () => { mountRef.current = false; document.removeEventListener('visibilitychange', initialize); };
  }, [refreshBoard, fetchSettings, refreshConnection]);

  const connected = vm?.connected ?? settingsVm?.connected ?? false;
  // PAT 失效（M5-dg）：重登录态判据——整表替换快照、隐藏工具条、渲染重连入口。
  const authInvalidated = vm?.authInvalidated ?? false;
  const workspaces = vm?.workspaces ?? settingsVm?.workspaces ?? [];
  const hasWorkspaces = workspaces.length > 0;

  // 成员资格由后端限频校准；即便空间为空也发需求信号，变更由设置事件回流。
  // 不等待 sync 结果、不以其完成为由重读看板；空集没有可轮询的板。
  useEffect(() => {
    if (source !== 'multica' || !connected || authInvalidated) return;
    let lastWake = -Infinity;
    const requestVisibleData = (initial: boolean) => {
      if (document.visibilityState !== 'visible') return;
      const now = performance.now();
      if (now - lastWake < BOARD_WAKE_COALESCE_MS) return;
      lastWake = now;
      void requestMulticaWorkspaceSync().catch(() => { /* best effort; retry on next tick */ });
      if (!initial && vmRef.current?.workspaces.length) void refreshBoard(false);
    };
    requestVisibleData(true); // mount/连接事件已读板，不能再拉一次。
    const wake = () => requestVisibleData(false);
    const timer = window.setInterval(wake, REMOTE_TASK_REFRESH_INTERVAL_MS);
    window.addEventListener('focus', wake);
    document.addEventListener('visibilitychange', wake);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener('focus', wake);
      document.removeEventListener('visibilitychange', wake);
    };
  }, [source, connected, authInvalidated, refreshBoard]);

  // 来源指针来自服务端 VM（`desktop_remote_task_source`，如 "multica"）：vm 到达后同步到本地选择器
  // 镜像 state。注册表外的值不进选择器（保持 UI 闭集），prefill 绑定仍以 vm.source 为准。
  const vmSource = vm?.source;
  useEffect(() => {
    if (vmSource && vmSource !== source && isRemoteTaskSource(vmSource)) {
      setSource(vmSource);
    }
  }, [vmSource, source]);

  // 有效选定工作空间：用户选择优先；失效（被移除/未绑定）则回退 lastActive -> 首个。恒为合法 id 或 ''。
  // lastActive 也要校验是否仍存在于当前 workspaces，避免移除活跃空间后回退到已失效 id（state §4）。
  const effectiveWorkspaceId = useMemo(() => {
    if (workspaces.length === 0) return '';
    if (selectedWorkspaceId && workspaces.some((w) => w.id === selectedWorkspaceId)) {
      return selectedWorkspaceId;
    }
    const lastActive = vm?.lastActiveWorkspaceId ?? settingsVm?.activeWorkspaceId;
    if (lastActive && workspaces.some((w) => w.id === lastActive)) {
      return lastActive;
    }
    return workspaces[0].id;
  }, [workspaces, selectedWorkspaceId, vm?.lastActiveWorkspaceId, settingsVm?.activeWorkspaceId]);

  const workspaceBoard = vm?.boardsByWorkspace[effectiveWorkspaceId] ?? null;
  // 选定空间从未成功同步（本轮缺席且无上一轮快照）→ 同步降级态（提示 + 重试）。
  const boardMissing = connected && hasWorkspaces && !workspaceBoard;
  // 「状态同步暂不可用」跟随选定空间（设计 §7.3「板面保留上一轮」）：本轮保留快照的正是
  // 用户看着的板才提示；他空间保留不污染当前新鲜视图。切换空间即时重算（派生态）。
  const syncDegraded = retainedWorkspaceIds.has(effectiveWorkspaceId);
  const removedIds = removedByWorkspace[effectiveWorkspaceId] ?? EMPTY_REMOVED_IDS;
  // 投影 = 类型过滤 ∩ 检索过滤 ∩ 未移出：三级都是纯客户端过滤，不触碰数据源。
  const selectedIssues = useMemo(() => {
    const cards = workspaceBoard?.issues ?? [];
    return filterCardsBySearch(filterCardsByIssueKind(cards, issueKindFilter), searchQuery).filter(
      (card) => !removedIds.has(card.issueId),
    );
  }, [workspaceBoard, issueKindFilter, searchQuery, removedIds]);
  const selectedDirectTasks = useMemo(() => {
    const tasks = workspaceBoard?.directTasks ?? [];
    const needle = searchQuery.trim().toLowerCase();
    return tasks.filter((task) => {
      if (removedIds.has(task.id)) return false;
      if (issueKindFilter !== 'all' && task.kind !== issueKindFilter) return false;
      if (needle && !task.title.toLowerCase().includes(needle)) return false;
      return true;
    });
  }, [workspaceBoard, issueKindFilter, searchQuery, removedIds]);
  const activeWorkspaceName = workspaces.find((w) => w.id === effectiveWorkspaceId)?.name ?? '';

  // Scope a user operation to its original binding and selection, including a return to the same ID.
  function actionScope() {
    const identity = binding.current;
    const generation = selectionGeneration.current;
    return () => mountRef.current && identity === binding.current && generation === selectionGeneration.current;
  }

  async function handlePrepareRemoteTask(task: RemoteTaskVm) {
    if (!task.workspaceId || syncDegraded) return;
    const current = actionScope();
    setBusyKey(task.id);
    setError(null);
    try {
      // claim-at-send 的只读取：拿到需求正文（pending 列表只有 thread_name，正文仅任务详情里有），
      // **不领取任务**（任务仍 queued）——只在发送时由 start_remote_conversation_run claim+start。
      // 删 chip 只清本地绑定、不触碰服务端，故此处不持有任何 lease。
      const detail = await getRemoteTaskRequirement(task.id, task.workspaceId);
      if (!current()) return;
      const requirement = detail.requirement ?? detail.title ?? '';
      // 绑定记 source + remoteTaskId + workspaceId（决策 a/c）：source 是通用层路由键，
      // 本地工作区延迟到执行时由 composer 下拉选，不再随绑定钉死。
      // 发送时 input.projectId（下拉值）-> startRemoteConversationRun。
      // attachments 为元数据展示（输入框附件可见性）：文件本体发送时由后端用 claim 令牌下载。
      composerDraft.prefill(requirement, {
        source: vmSource ?? source,
        remoteTaskId: task.id,
        workspaceId: task.workspaceId,
        title: task.title,
        attachments: detail.attachments,
      });
      // 落 conversation-home：composer 已预填正文 + 远程绑定；本地工作区由 App 预选最近活跃，用户可改（决策 c/d）。
      onPrepareRemoteTask();
    } catch (err) {
      if (current()) setError(displayAppError(t, err));
    } finally {
      if (current()) setBusyKey(null);
    }
  }

  // 重新执行（multica 任务重试改造）：rerun 202 后直接重取看板（server pending 单一事实源，
  // 新任务按 id 天然去重，不做本地注入）。非 202/网络错误按错误码原样回显（可重试）；
  // 400 的业务 message 已由后端透传进错误 params。目标 = 卡内最新带本地链接的终态 task。
  async function handleRerun(task: RemoteTaskVm) {
    if (readOnly || syncDegraded) return;
    const current = actionScope();
    setBusyKey(task.id);
    setError(null);
    try {
      await rerunRemoteTask(task.id);
      if (current()) await refreshBoard();
    } catch (err) {
      if (current()) setError(displayAppError(t, err));
    } finally {
      if (current()) setBusyKey(null);
    }
  }

  // issue 卡「移出列表」，按卡内构成分派（设计 §7.2 移出语义）：
  // - 全终态卡：单次提交点击时这张卡的历史；切换 workspace 只丢弃迟到的 UI 回包。
  // - 含 active task 卡（含 active+终态混合卡）：仅当前视图隐藏（刷新恢复）——本地终态
  //   历史保留（回看/徽标不丢），卡随 active 行每次从服务端/内存重建，视图过滤即全部语义。
  async function handleRemoveCard(card: RemoteIssueVm) {
    if (readOnly || syncDegraded) return;
    const current = actionScope();
    if (hasActiveTask(card)) {
      if (current()) markRemovedFromView(effectiveWorkspaceId, card.issueId);
      return;
    }
    setBusyKey(card.issueId);
    setError(null);
    try {
      const taskIds = card.tasks.map(task => task.id);
      await removeRemoteCompletedIssueTasks(effectiveWorkspaceId, card.issueId, taskIds);
      const board = vmRef.current;
      if (!current() || !board) return;
      const removal = { bindingGeneration: board.bindingGeneration, workspaceId: effectiveWorkspaceId,
        issueId: card.issueId, taskIds: new Set(taskIds) };
      const result = reconcileCompletedRemoval(board, removal);
      if (result.board !== board) {
        vmRef.current = result.board;
        setVm(result.board);
      }
      const flight = flights.current.get(effectiveWorkspaceId);
      if (flight) {
        (flight.completedRemovals ??= []).push(removal);
      } else if (result.partial) {
        void refreshBoard();
      }
    } catch (err) {
      if (current()) setError(displayAppError(t, err));
    } finally {
      if (current()) setBusyKey(null);
    }
  }

  // 直接任务移出（原语义）：终态行真删除本地历史；active 行纯视图过滤。
  async function handleRemoveDirectTask(task: RemoteTaskVm) {
    if (readOnly || syncDegraded) return;
    const current = actionScope();
    const terminal = task.status === 'completed' || task.status === 'failed';
    if (terminal) {
      setBusyKey(task.id);
      setError(null);
      try {
        await removeRemoteCompletedTask(task.id);
        if (current()) markRemovedFromView(effectiveWorkspaceId, task.id);
      } catch (err) {
        if (current()) setError(displayAppError(t, err));
      } finally {
        if (current()) setBusyKey(null);
      }
      return;
    }
    markRemovedFromView(effectiveWorkspaceId, task.id);
  }

  function markRemovedFromView(workspaceId: string, id: string) {
    if (!workspaceId) return;
    setRemovedByWorkspace((prev) => {
      const current = prev[workspaceId];
      if (current?.has(id)) return prev;
      const nextSet = new Set(current ?? []);
      nextSet.add(id);
      return { ...prev, [workspaceId]: nextSet };
    });
  }

  async function handleWorkspaceChange(id: string) {
    if (desired.current === id) return;
    const generation = ++selectionGeneration.current;
    setBoardError(null);
    setBusyKey(null);
    desired.current = id;
    setSelectedWorkspaceId(id);
    setLoading(true);
    setError(null);
    if (vmRef.current?.boardsByWorkspace[id]) setRetainedWorkspaceIds(prev => new Set([...prev, id]));
    void refreshBoard();
    if (readOnly) return;
    // 持久化活跃工作空间（best-effort；本地已即时切换，失败只回显错误，不回滚选择）。
    // 选择写入与新空间读取独立，不等待持久化。
    try {
      await setActiveMulticaWorkspace(id);
    } catch (err) {
      if (selectionGeneration.current !== generation || !mountRef.current) return;
      setError(displayAppError(t, err));
    }
  }

  const accountLabel = settingsVm?.connectedAccount?.email
    ?? settingsVm?.connectedAccount?.name
    ?? t('remote.taskManagement.account.connected');
  /// 来源展示名（注册表名片）：空状态/连接弹窗文案的 {{source}} 插值来源，不散写品牌名。
  const sourceLabel = remoteTaskSourceLabel(t, source);

  return (
    <Page flush className="flex flex-col">
      <PageHeader
        variant="integrated"
        icon={<Globe />}
        title={<span className="text-title">{t('remote.taskManagement.title')}</span>}
        actions={
          /* 来源（根选择器）放页头：与定时任务管理页 actions 槽同构；为未来多来源保留切换位，当前仅 multica */
          <div className="flex items-center gap-2">
            <span className="text-xs text-muted-foreground">{t('remote.taskManagement.source.label')}</span>
            <Select value={source} onValueChange={(v) => setSource(v as RemoteTaskSource)}>
              <SelectTrigger size="sm" className="w-[140px]">
                <SelectValue />
              </SelectTrigger>
              <SelectContent align="start">
                {REMOTE_TASK_SOURCES.map((s) => (
                  <SelectItem key={s.value} value={s.value}>{t(s.labelKey)}</SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
        }
      />

      {/*
        顶部工具栏（内网初测上移）：工作空间管理（Popover picker，内嵌添加/移除）+ 类型过滤 +
        搜索在左，账号 / 平台跳转 / 刷新在右——筛选控件一眼可见。固定在滚动区外，不随板面滚走。
        来源（根选择器）在页头 actions；此处仅 multica 专属控件，受 source + 连接态门控；
        PAT 失效（重登录态）下账号/刷新控件随板面一并隐藏，不渲染空壳工具条。
      */}
      {source === 'multica' && connected && !authInvalidated && (
        <div
          data-testid="remote-board-toolbar"
          className="flex shrink-0 flex-wrap items-center gap-3 border-b border-border/60 bg-background/60 px-5 py-2.5 backdrop-blur xl:px-6"
        >
          <div className="flex flex-wrap items-center gap-2">
            {/* 工作空间 Popover picker：选择立即切换，仅读取选定空间。
                绑定列表 ≡ multica 成员资格列表（自动镜像），无本地添加/移除入口。 */}
            {hasWorkspaces && (
              <Popover open={workspacePickerOpen} onOpenChange={setWorkspacePickerOpen}>
                <PopoverTrigger asChild>
                  <Button variant="outline" size="sm" className="max-w-[220px] gap-1.5">
                    <Folders className="size-3.5 shrink-0" />
                    <span className="truncate">{activeWorkspaceName}</span>
                    <ChevronDown className="size-3 shrink-0 opacity-50" />
                  </Button>
                </PopoverTrigger>
                <PopoverContent align="start" className="w-[260px] p-0">
                  <div className="max-h-64 overflow-auto p-1">
                    {workspaces.map((w) => (
                      <div
                        key={w.id}
                        className={cn(
                          'flex items-center gap-1 rounded-sm p-1',
                          w.id === effectiveWorkspaceId && 'bg-accent text-accent-foreground',
                        )}
                      >
                        <button
                          type="button"
                          data-testid={`ws-pick-${w.id}`}
                          className="flex min-w-0 flex-1 items-center px-1 py-0.5 text-left text-sm"
                          onClick={() => {
                            void handleWorkspaceChange(w.id);
                            setWorkspacePickerOpen(false);
                          }}
                        >
                          <span className="truncate">{w.name}</span>
                        </button>
                      </div>
                    ))}
                  </div>
                </PopoverContent>
              </Popover>
            )}

            {/* 类型过滤（story dev/test 拆分）：纯客户端过滤已加载卡列表，瞬时状态不持久化。 */}
            {hasWorkspaces && (
              <Select value={issueKindFilter} onValueChange={(v) => setIssueKindFilter(v as IssueKindFilter)}>
                <SelectTrigger size="sm" className="w-[120px]" aria-label={t('remote.taskManagement.issueKindFilter.label')}>
                  <ListFilter className="size-3.5 shrink-0 text-muted-foreground" />
                  <SelectValue />
                </SelectTrigger>
                <SelectContent align="start">
                  {ISSUE_KIND_FILTERS.map((value) => (
                    <SelectItem key={value} value={value}>
                      {t(`remote.taskManagement.issueKindFilter.${value}`)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            )}

            {/* 卡片/任务检索：纯客户端大小写不敏感子串过滤（issue 标题/key + 卡内 task 标题），瞬时状态不持久化。 */}
            {hasWorkspaces && (
              <div className="relative w-[180px]">
                <Search className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
                <Input
                  className="h-8 pl-8"
                  value={searchQuery}
                  onChange={(event) => setSearchQuery(event.target.value)}
                  placeholder={t('remote.taskManagement.searchPlaceholder')}
                  aria-label={t('remote.taskManagement.searchPlaceholder')}
                  data-testid="task-search-input"
                />
              </div>
            )}
          </div>

          <div className="ml-auto flex items-center gap-2">
            {/* 账号标识（纯展示）：连接身份信息。不设切换账号/断开连接入口——用户只在首次连接，
                后续无切换/断开场景（换账号/换地址走连接与地址设置弹窗即可覆盖）。 */}
            <span className="flex min-w-0 max-w-[200px] items-center gap-1.5 text-xs text-muted-foreground">
              <User className="size-3.5 shrink-0" />
              <span className="truncate">{accountLabel}</span>
            </span>

            {/* 快捷跳转 multica 平台（app_url = 平台 Web 前端地址，settings VM 已加载）：
                工具栏已受 source === 'multica' 门控；地址未配置（null）时不渲染。 */}
            {settingsVm?.multicaAppUrl && (
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button
                    size="icon"
                    variant="ghost"
                    className="size-7"
                    aria-label={t('remote.taskManagement.openPlatform', { source: sourceLabel })}
                    onClick={() => void openExternalUrl(settingsVm.multicaAppUrl!)}
                  >
                    <ExternalLink className="size-3.5" />
                  </Button>
                </TooltipTrigger>
                <TooltipContent side="top" className="text-xs">
                  {t('remote.taskManagement.openPlatform', { source: sourceLabel })}
                </TooltipContent>
              </Tooltip>
            )}

            {/* 手动刷新 */}
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  size="icon"
                  variant="ghost"
                  className="size-7"
                  disabled={refreshing}
                  onClick={handleManualRefresh}
                  aria-label={t('common.refresh')}
                >
                  <RotateCw className={cn('size-3.5', refreshing && 'animate-spin')} />
                </Button>
              </TooltipTrigger>
              <TooltipContent side="top" className="text-xs">{t('common.refresh')}</TooltipContent>
            </Tooltip>
          </div>
        </div>
      )}

      {/* 穿模修复（内网三测反馈）：滚动容器不带顶部 padding——sticky 列头吸附在内容顶边、
          裁剪在 padding box 顶边，容器 pt 会让卡片从列头上方穿出。顶部留白由吸顶 header
          自带 pt 承担；下列非看板状态容器各自补回等量留白（pt-13/xl:pt-14 = 旧 pt + py-8）。 */}
      <div className="min-h-0 flex-1 overflow-y-auto px-5 pb-5 xl:px-6 xl:pb-6">
        {source !== 'multica' ? null : loading && (!vm || boardMissing) ? (
          <div className="flex items-center justify-center pt-13 pb-8 xl:pt-14">
            <Loader2 className="size-4 animate-spin text-muted-foreground" />
          </div>
        ) : vm === null && boardError ? (
          /* 冷启动即失败（设计 §3.5-4）：不出半成品看板，显示错误 + 重试入口。 */
          <div className="flex flex-col items-center gap-3 px-3 pt-13 pb-8 text-center xl:pt-14">
            <WifiOff className="size-5 text-muted-foreground" />
            <p className="text-sm font-medium text-sidebar-foreground">{t('remote.taskManagement.syncUnavailable')}</p>
            <p className="max-w-[420px] text-xs text-muted-foreground">{boardError}</p>
            <Button size="sm" variant="outline" disabled={refreshing} onClick={handleManualRefresh}>
              <RotateCw className={cn('mr-1.5 size-3.5', refreshing && 'animate-spin')} />
              {t('common.retry')}
            </Button>
          </div>
        ) : !connected ? (
          <div className="flex flex-col items-center gap-3 px-3 pt-13 pb-8 text-center xl:pt-14">
            <WifiOff className="size-5 text-muted-foreground" />
            <p className="text-sm font-medium text-sidebar-foreground">{t('conversation.sidebar.remoteTasks.emptyTitle', { source: sourceLabel })}</p>
            <p className="text-xs text-muted-foreground">{t('conversation.sidebar.remoteTasks.emptyDescription', { source: sourceLabel })}</p>
            <div className="flex items-center gap-1.5">
              {/* 连接按钮先弹纯确认弹窗（展示生效地址，可连接中取消）；改地址走旁边的设置 icon */}
              <Button size="sm" variant="outline" onClick={() => setConnectionDialog('connect')}>
                <Wifi className="mr-1.5 size-3.5" />
                {t('conversation.sidebar.remoteTasks.connectButton', { source: sourceLabel })}
              </Button>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button
                    size="icon"
                    variant="ghost"
                    className="size-7 text-muted-foreground"
                    aria-label={t('conversation.sidebar.remoteTasks.connectionSettings')}
                    onClick={() => setConnectionDialog('settings')}
                  >
                    <Settings className="size-3.5" />
                  </Button>
                </TooltipTrigger>
                <TooltipContent side="top" className="text-xs">{t('conversation.sidebar.remoteTasks.connectionSettings')}</TooltipContent>
              </Tooltip>
            </div>
          </div>
        ) : authInvalidated ? (
          /* PAT 已失效（M5-dg）：重登录态优先于一切看板状态——保留快照/降级提示/工具条全部
             让位（数据不可能再新鲜），按钮复用连接确认弹窗（重连即 connect_multica 换发新 PAT）。 */
          <div className="flex flex-col items-center gap-3 px-3 pt-13 pb-8 text-center xl:pt-14">
            <WifiOff className="size-5 text-muted-foreground" />
            <p className="text-sm font-medium text-sidebar-foreground">{t('remote.taskManagement.authInvalidated.title')}</p>
            <p className="max-w-[420px] text-xs text-muted-foreground">{t('remote.taskManagement.authInvalidated.description', { source: sourceLabel })}</p>
            <Button size="sm" variant="outline" onClick={() => setConnectionDialog('connect')}>
              <Wifi className="mr-1.5 size-3.5" />
              {t('remote.taskManagement.authInvalidated.reconnect')}
            </Button>
          </div>
        ) : !hasWorkspaces ? (
          /* 已连接但无工作空间（强镜像）：加入的工作区自动出现在这里——引导去 multica 平台加入 */
          <div className="flex flex-col items-center gap-3 px-3 pt-13 pb-8 text-center xl:pt-14">
            <Folders className="size-5 text-muted-foreground" />
            <p className="text-xs text-muted-foreground">{t('conversation.sidebar.remoteTasks.noWorkspacesBound', { source: sourceLabel })}</p>
            {settingsVm?.multicaAppUrl && (
              <Button
                size="sm"
                variant="outline"
                onClick={() => void openExternalUrl(settingsVm.multicaAppUrl!)}
              >
                <ExternalLink className="mr-1.5 size-3.5" />
                {t('remote.taskManagement.openPlatform', { source: sourceLabel })}
              </Button>
            )}
          </div>
        ) : boardMissing ? (
          /* 选定空间本轮同步失败且无上一轮快照（冷启动部分失败）：提示 + 重试，不出空 6 列
             （空列会被误读为「无 issue」，设计 §3.5-4 不出半成品看板）。 */
          <div className="flex flex-col items-center gap-3 px-3 pt-13 pb-8 text-center xl:pt-14">
            <p className="text-sm font-medium text-sidebar-foreground">{t('remote.taskManagement.syncUnavailable')}</p>
            <Button size="sm" variant="outline" disabled={refreshing} onClick={handleManualRefresh}>
              <RotateCw className={cn('mr-1.5 size-3.5', refreshing && 'animate-spin')} />
              {t('common.retry')}
            </Button>
          </div>
        ) : (
          // key：切换工作空间时重挂载，重置列内「加载更多」的分批呈现状态。
          <RemoteTaskBoard
            key={effectiveWorkspaceId}
            issues={selectedIssues}
            directTasks={selectedDirectTasks}
            busyKey={busyKey}
            syncDegraded={syncDegraded}
            onPrepare={(task) => void handlePrepareRemoteTask(task)}
            onRerun={(card, task) => void handleRerun(task)}
            onRemoveCard={handleRemoveCard}
            onRemoveDirectTask={handleRemoveDirectTask}
            onSelectRun={onSelectRun}
          />
        )}

        {(error || (vm && boardError)) && <p className="px-1 pt-2 text-xs text-destructive">{error || boardError}</p>}
      </div>

      {/* 连接确认弹窗（纯确认 + 连接中取消）与地址设置弹窗（只保存）互斥单飞行 */}
      <MulticaConnectDialog
        open={connectionDialog === 'connect'}
        onOpenChange={(open) => { if (!open) setConnectionDialog(null); }}
        settingsVm={settingsVm}
        sourceLabel={sourceLabel}
        onConnected={refreshConnection}
      />
      <MulticaConnectionSettingsDialog
        open={connectionDialog === 'settings'}
        onOpenChange={(open) => { if (!open) setConnectionDialog(null); }}
        settingsVm={settingsVm}
      />
    </Page>
  );
}
