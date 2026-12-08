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
import { RemoteTaskBoard } from '@/components/conversation/RemoteTaskBoard';
import { MulticaConnectDialog } from '@/components/conversation/MulticaConnectDialog';
import { MulticaConnectionSettingsDialog } from '@/components/conversation/MulticaConnectionSettingsDialog';
import { cn } from '@/lib/utils';
import { useConversationComposerDraft } from '@/lib/conversation-composer-draft';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import { isRemoteTaskSource, REMOTE_TASK_SOURCES, remoteTaskSourceLabel, type RemoteTaskSource } from '@/lib/remote-sources';
import {
  getMulticaSettings,
  getRemoteExecutionSummary,
  getRemoteExecutionHistory,
  getRemoteIssueBoard,
  getRemoteTaskRequirement,
  openExternalUrl,
  removeRemoteCompletedTask,
  requestMulticaWorkspaceSync,
  rerunRemoteIssue,
  setActiveMulticaWorkspace,
  subscribeRemoteSourceSettingsUpdates,
  subscribeRemoteTaskUpdates,
} from '@/api';
import { displayAppError } from '@/i18n';
import type {
  ConversationRunLocatorVm,
  MulticaSettingsVm,
  RemoteIssueBoardVm,
  RemoteIssueVm,
  RemoteTaskVm,
} from '@/types';

/**
 * issue 类型过滤（story dev/test 拆分）：`all` = 不过滤；`dev`/`test` = 仅该类型。
 *
 * `bug`/`general` 只在「全部」出现——三档贴合本次拆分场景（开发/测试两条主线），
 * 不为闭集枚举铺全量过滤 UI；后续需要再扩一档，成本为零。
 * 纯客户端过滤已加载列表（O(n)，无新请求）：multica 已确认无需 `?kind=` 服务端过滤。
 * 只按 issue 镜像的 `kind` 过滤，与本机 task 列表无关。
 * 瞬时 UI 状态（useState），不持久化（ui-interaction §7：不记忆临时业务输入）。
 */
const ISSUE_KIND_FILTERS = ['all', 'dev', 'test'] as const;
type IssueKindFilter = (typeof ISSUE_KIND_FILTERS)[number];

const REMOTE_TASK_REFRESH_INTERVAL_MS = 10_000;
// 系统可能连续发送 focus / visibilitychange；与相邻 tick 合并，第一次唤醒不等待。
const BOARD_WAKE_COALESCE_MS = 1_000;

type Removal = { order: number } & ({ domain: 'execution' } | { domain: 'history'; locator: ConversationRunLocatorVm });
const EMPTY_REMOVALS: ReadonlyMap<string, Removal> = new Map();

/// 纯函数：按类型过滤 issue 卡（接口层可单测）。`all` 原样返回；dev/test 仅保留
/// `card.kind` 匹配的卡。未知/缺失 kind 只在「全部」出现——旧 server 不发类型字段时
/// 所有卡都是 `null`，此时选开发/测试会把卡**全部过滤掉**（可见列皆空）。这是版本解耦下的
/// 既定行为（默认「全部」故不影响用户），不是遗漏：类型过滤的前提就是拿到了类型字段。
export function filterCardsByIssueKind<T extends RemoteIssueVm>(cards: T[], filter: IssueKindFilter): T[] {
  if (filter === 'all') return cards;
  return cards.filter((card) => card.kind === filter);
}

/// 搜索只依赖 issue 镜像；pending 波动不能改变同一查询下的卡片集合。
export function filterCardsBySearch<T extends RemoteIssueVm>(cards: T[], query: string): T[] {
  const needle = query.trim().toLowerCase();
  return needle ? cards.filter(card => card.title.toLowerCase().includes(needle) || card.issueKey?.toLowerCase().includes(needle)) : cards;
}

/// 只留当前选择的一份完整板。授权未失效的临时错误可以保留同域快照。
export function mergeBoardSnapshot(previous: RemoteIssueBoardVm | null, next: RemoteIssueBoardVm, workspaceId = selectBoardWorkspace(next, null)) {
  if (!next.connected || next.authInvalidated) return { board: next, retainedWorkspaceIds: [] as string[] };
  const allowed = workspaceId && next.inaccessibleWorkspaceId !== workspaceId && next.workspaces.some(w => w.id === workspaceId);
  const fresh = allowed && next.boardsByWorkspace[workspaceId]?.syncComplete ? next.boardsByWorkspace[workspaceId] : undefined;
  const retained = !fresh && allowed && previous?.bindingGeneration === next.bindingGeneration ? previous.boardsByWorkspace[workspaceId] : undefined;
  const boardsByWorkspace = workspaceId && (fresh || retained) ? { [workspaceId]: (fresh ?? retained)! } : {};
  return { board: { ...next, boardsByWorkspace }, retainedWorkspaceIds: retained && workspaceId ? [workspaceId] : [] };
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

interface BoardFlight {
  pending: boolean;
  promise: Promise<void>;
}

type RowsDomain = 'execution' | 'history';
type ExecutionRead = { workspaceId: string; bindingGeneration: number; selection: number; origin: string };
// null partial means the baseline is current; an empty partial still means eligibility is unknown.
type ExecutionView = { scope: ExecutionRead; order: number; baseline: RemoteTaskVm[]; partial: RemoteTaskVm[] | null };
// A 202 is not a replacement task. Fence only the queued IDs seen at submission,
// until post-response reads no longer report them (the new task need not be local).
type Replacement = { workspaceId: string; generation: number; issueId: string; oldIds: Set<string>; after: number; unconfirmed: boolean };
type RerunNotice = { scope: ExecutionRead; result: 'rerunAccepted' | 'rerunUnconfirmed' | null; error?: string };

interface RemoteTaskManagementPageProps {
  /// 直达指定远程/本地 run 的会话页（复用本地侧栏 onSelectRun 同路径）。
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
  /// 只读预填后进入会话准备页；用户发送时才领取 task。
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
 * Issue 快照决定卡片，本机执行摘要决定 task 入口。两者独立刷新、各自合并并发读取。
 * 暂时失败可保留同域已知内容；切换绑定或失去权限则撤销展示和操作资格。
 */
export function RemoteTaskManagementPage({
  onSelectRun,
  onPrepareRemoteTask,
}: RemoteTaskManagementPageProps) {
  const { t } = useTranslation();
  const readOnly = useReadOnlyExperience();
  const composerDraft = useConversationComposerDraft();
  const [vm, setVm] = useState<RemoteIssueBoardVm | null>(null);
  const [publishedBoardRead, setPublishedBoardRead] = useState<{ workspaceId: string; generation: number; selection: number; order: number } | null>(null);
  const [settingsVm, setSettingsVm] = useState<MulticaSettingsVm | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [boardError, setBoardError] = useState<string | null>(null);
  const [busy, setBusy] = useState<{ key: string } | null>(null);
  const busyKey = busy?.key ?? null;
  const [rerunNotice, setRerunNotice] = useState<RerunNotice | null>(null);
  function startBusy(key: string) {
    const op = { key };
    setBusy(op);
    return () => { if (mountRef.current) setBusy(owner => owner === op ? null : owner); };
  }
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
  // 直接任务可以移出视图；issue 镜像没有本地移除路径。
  const [removedByWorkspace, setRemovedByWorkspace] = useState<Record<string, ReadonlyMap<string, Removal>>>({});
  const [inaccessible, setInaccessible] = useState<ReadonlySet<string>>(new Set());
  const [execution, setExecution] = useState<ExecutionView | null>(null);
  const executionScope = useRef<ExecutionRead | null>(null);
  const [history, setHistory] = useState<{ scope: ExecutionRead; tasks: RemoteTaskVm[]; unavailable: boolean } | null>(null);
  const rowFlights = useRef<Partial<Record<RowsDomain, BoardFlight & { scope: ExecutionRead }>>>({});
  const [replacements, setReplacements] = useState<ReadonlyMap<string, Replacement>>(new Map());
  const issuingRerun = useRef(new Set<string>());
  const mountRef = useRef(true);
  // One flight per requested workspace. Switching does not queue behind another workspace;
  // only the current selection generation can publish data, errors or loading state.
  const desired = useRef<string | null>(null);
  const selectionGeneration = useRef(0);
  const flights = useRef(new Map<string | null, BoardFlight & { controller: AbortController }>());
  const cancelBoards = useCallback(() => {
    for (const flight of flights.current.values()) flight.controller.abort();
    flights.current.clear();
  }, []);
  const vmRef = useRef<RemoteIssueBoardVm | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const binding = useRef<number | null>(null);
  // Settings and board commands both capture local identities before board HTTP. Order their
  // observations by request start, not completion; cards are never membership authority.
  const readSequence = useRef(0);
  // A cached board (or its absence) is not a timestamp for workspace authorization.
  const accessOrder = useRef(new Map<string, number>());
  const membership = useRef<{ order: number; identity: BoardIdentity } | null>(null);
  const hiddenBoardDemand = useRef<'none' | 'sample' | 'invalidate'>('none');
  const hiddenSettingsDirty = useRef(false);
  const settingsGeneration = useRef(0);
  const rediscover = useRef<() => void>(() => {});
  // Board、设置、执行摘要共享绑定代次。更高代先撤销全部旧权限；来自任一域的低代结果无效。
  const observeBinding = useCallback((next: number) => {
    if (binding.current !== null && next < binding.current) return 'obsolete';
    const replaced = binding.current !== null && next > binding.current;
    binding.current = next;
    if (!replaced) return 'same';
    ++selectionGeneration.current;
    vmRef.current = null; membership.current = null; executionScope.current = null; accessOrder.current.clear();
    desired.current = null; cancelBoards();
    setVm(null); setSettingsVm(null); setExecution(null); setHistory(null); setSelectedWorkspaceId(null);
    setInaccessible(new Set()); setRemovedByWorkspace({}); setRetainedWorkspaceIds(new Set());
    setReplacements(new Map());
    setBusy(null); setRerunNotice(null); setError(null); setBoardError(null); setLoading(true);
    return 'replaced';
  }, [cancelBoards]);
  const refreshRows = useCallback(function refreshRows(domain: RowsDomain, invalidate = true): Promise<void> {
    const scope = executionScope.current;
    if (!scope || document.visibilityState !== 'visible') return Promise.resolve();
    const existing = rowFlights.current[domain];
    if (existing?.scope === scope) {
      if (invalidate) existing.pending = true;
      return existing.promise;
    }
    const order = ++readSequence.current;
    const current = () => mountRef.current && executionScope.current === scope && selectionGeneration.current === scope.selection && binding.current === scope.bindingGeneration;
    const flight = { scope, pending: false, promise: Promise.resolve() };
    rowFlights.current[domain] = flight;
    const unavailable = () => {
      if (!current()) return;
      if (domain === 'history') {
        setHistory(prev => ({ scope, tasks: prev?.scope === scope ? prev.tasks : [], unavailable: true }));
        return;
      }
      setExecution(prev => prev?.scope === scope
        ? (prev.partial === null ? { ...prev, partial: [] } : prev)
        : { scope, order, baseline: [], partial: [] });
    };
    flight.promise = (domain === 'history' ? getRemoteExecutionHistory : getRemoteExecutionSummary)(scope.workspaceId).then(summary => {
      if (!mountRef.current) return;
      const transition = observeBinding(summary.bindingGeneration);
      if (transition === 'replaced') { rediscover.current(); return; }
      if (transition === 'obsolete' || !current()) return;
      if (summary.workspaceId !== scope.workspaceId || summary.bindingGeneration !== scope.bindingGeneration) { unavailable(); return; }
      if (domain === 'history') {
        if (summary.syncComplete) setHistory({ scope, tasks: summary.tasks, unavailable: false });
        else unavailable();
      } else if (summary.syncComplete) setExecution({ scope, order, baseline: summary.tasks, partial: null });
      else setExecution(prev => ({ scope, order, baseline: prev?.scope === scope ? prev.baseline : [], partial: summary.tasks }));
      if (summary.syncComplete) setRemovedByWorkspace(prev => {
        if (!prev[scope.workspaceId]) return prev;
        const retained = new Map([...prev[scope.workspaceId]].filter(([, removedAt]) => removedAt.domain !== domain || removedAt.order >= order));
        if (retained.size === prev[scope.workspaceId].size) return prev;
        const next = { ...prev }; if (retained.size) next[scope.workspaceId] = retained; else delete next[scope.workspaceId];
        return next;
      });
    }).catch(unavailable).finally(() => {
      if (rowFlights.current[domain] !== flight) return;
      delete rowFlights.current[domain];
      if (current() && flight.pending) return refreshRows(domain, false);
    });
    return flight.promise;
  }, [observeBinding]);
  const refreshHistory = useCallback((invalidate = true) => refreshRows('history', invalidate), [refreshRows]);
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
    const flight = { pending: false, promise: Promise.resolve(), controller: new AbortController() };
    flights.current.set(id, flight);
    flight.promise = getRemoteIssueBoard(id, flight.controller.signal).then(response => {
      const next = { ...response };
      if (!mountRef.current) return;
      const selected = current() && !flight.controller.signal.aborted;
      const transition = observeBinding(next.bindingGeneration);
      if (transition === 'obsolete') return;
      if (next.authInvalidated) {
        // A PAT is revoked for the whole binding, even when the request lost its display target.
        const invalid = { ...(vmRef.current ?? next), authInvalidated: true, boardsByWorkspace: {} };
        vmRef.current = invalid; executionScope.current = null;
        setVm(invalid); setExecution(null); setHistory(null); setBusy(null); setRerunNotice(null);
        setError(null); setBoardError(null); setLoading(false); setRefreshing(false);
        return;
      }
      if (vmRef.current?.authInvalidated) return; // Reconnect installs a new binding generation.
      const known = membership.current;
      const newerMembership = known && known.order > order && known.identity.bindingGeneration === next.bindingGeneration;
      const identity = newerMembership ? known.identity : next;
      const active = selectBoardWorkspace(identity, id);
      const denied = next.inaccessibleWorkspaceId;
      if (denied && identity.connected && identity.workspaces.some(w => w.id === denied)) {
        if (order < (accessOrder.current.get(denied) ?? 0)) return;
        accessOrder.current.set(denied, order);
        setInaccessible(prev => prev.has(denied) ? prev : new Set([...prev, denied]));
        const previous = vmRef.current;
        if (previous && (previous.boardsByWorkspace[denied] || executionScope.current?.workspaceId === denied)) {
          const boards = { ...previous.boardsByWorkspace };
          delete boards[denied];
          // Also fence an already pending action before the React effects drop its execution scope.
          vmRef.current = { ...previous, inaccessibleWorkspaceId: denied, boardsByWorkspace: boards };
          setVm(vmRef.current);
        }
      } else if (active && identity.connected && next.boardsByWorkspace[active]?.syncComplete) {
        // An authorized read may also arrive after leaving A. Record its order, not its card payload.
        if (order < (accessOrder.current.get(active) ?? 0)) return;
        accessOrder.current.set(active, order);
        setInaccessible(prev => {
          if (!prev.has(active)) return prev;
          const ids = new Set(prev); ids.delete(active); return ids;
        });
      }
      if (!selected) {
        if (transition === 'replaced') rediscover.current();
        return;
      }
      if (transition === 'replaced') { setRefreshing(false); setLoading(false); }
      setBoardError(null);
      if (newerMembership) {
        Object.assign(next, known.identity);
        next.boardsByWorkspace = authorizedBoards(next.boardsByWorkspace, known.identity);
      } else {
        const { bindingGeneration, workspaces, lastActiveWorkspaceId, connected } = next;
        membership.current = { order, identity: { bindingGeneration, workspaces, lastActiveWorkspaceId, connected } };
      }
      const merged = mergeBoardSnapshot(vmRef.current, next, active);
      vmRef.current = merged.board;
      setVm(merged.board);
      setPublishedBoardRead(active && merged.board.boardsByWorkspace[active]?.syncComplete && !merged.retainedWorkspaceIds.includes(active)
        ? { workspaceId: active, generation: next.bindingGeneration, selection: generation, order } : null);
      setRetainedWorkspaceIds(new Set(merged.retainedWorkspaceIds));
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
      if (!current() || flight.controller.signal.aborted || vmRef.current?.authInvalidated) return;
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
  }, [t, observeBinding]);

  const fetchSettings = useCallback(async (invalidation = false) => {
    const order = ++readSequence.current;
    const gen = ++settingsGeneration.current;
    try {
      const next = await getMulticaSettings();
      if (!mountRef.current) return;
      const transition = observeBinding(next.bindingGeneration);
      if (transition === 'obsolete' || (transition !== 'replaced' && gen !== settingsGeneration.current)) return;
      const replacement = transition === 'replaced';
      const identity: BoardIdentity = { bindingGeneration: next.bindingGeneration, connected: next.connected, workspaces: next.workspaces, lastActiveWorkspaceId: next.activeWorkspaceId };
      if (replacement || !membership.current || order > membership.current.order) {
        membership.current = { order, identity };
        const previous = vmRef.current;
        if (previous || invalidation) {
          const projected: RemoteIssueBoardVm = {
            source: previous?.source ?? 'multica', ...identity,
            authInvalidated: previous?.authInvalidated ?? false,
            boardsByWorkspace: authorizedBoards(previous?.boardsByWorkspace ?? {}, identity),
          };
          vmRef.current = projected;
          setVm(projected);
          const allowed = new Set(identity.workspaces.map(w => w.id));
          for (const id of accessOrder.current.keys()) if (!allowed.has(id)) accessOrder.current.delete(id);
          setRemovedByWorkspace(prev => Object.fromEntries(Object.entries(prev).filter(([id]) => allowed.has(id))));
          setRetainedWorkspaceIds(prev => new Set([...prev].filter(id => allowed.has(id))));
        }
        const active = identity.connected ? selectBoardWorkspace(identity, desired.current) : null;
        if (replacement || (invalidation && active !== desired.current)) {
          if (!replacement) { ++selectionGeneration.current; cancelBoards(); }
          desired.current = active;
          setSelectedWorkspaceId(active);
          setBoardError(null);
          setBusy(null);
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
  }, [t, refreshBoard, observeBinding, cancelBoards]);

  const refreshBoth = useCallback((invalidate = true) => Promise.all([refreshBoard(invalidate), refreshRows('execution', invalidate)]).then(() => {}), [refreshBoard, refreshRows]);
  const refreshVisible = useCallback((invalidate = true) => {
    void refreshHistory(invalidate);
    return refreshBoth(invalidate);
  }, [refreshHistory, refreshBoth]);
  const handleManualRefresh = useCallback(() => {
    setError(null);
    setBoardError(null);
    void refreshVisible();
  }, [refreshVisible]);
  const refreshConnection = useCallback(() => {
    if (document.visibilityState !== 'visible') {
      hiddenSettingsDirty.current = true;
      return refreshVisible();
    }
    // No board read for known empty membership; discovery starts the new explicit scope.
    const board = desired.current || !vmRef.current || flights.current.has(null)
      ? refreshVisible() : Promise.resolve();
    void fetchSettings(true);
    return board;
  }, [fetchSettings, refreshVisible]);

  useEffect(() => { rediscover.current = () => { void refreshConnection(); }; }, [refreshConnection]);
  useEventDrivenRefresh(() => { void refreshVisible(); }, [notify => subscribeRemoteTaskUpdates((sender, historyWorkspaceId) => {
    // Only the originating mount owns the guaranteed post-response reconciliation.
    const scope = executionScope.current;
    if (sender && sender === scope?.origin) return;
    if (historyWorkspaceId !== undefined) {
      if (scope?.workspaceId === historyWorkspaceId) void refreshHistory();
    } else notify();
  })]);
  useEventDrivenRefresh(() => { void refreshConnection(); }, [subscribeRemoteSourceSettingsUpdates]);
  useEffect(() => {
    mountRef.current = true;
    const initialize = () => {
      if (document.visibilityState !== 'visible') {
        if (flights.current.size) { cancelBoards(); hiddenBoardDemand.current = 'invalidate'; }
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
        void refreshVisible(invalidate);
      }
    };
    initialize();
    document.addEventListener('visibilitychange', initialize);
    return () => { mountRef.current = false;
      // A synchronous StrictMode effect replay keeps the same visible demand.
      queueMicrotask(() => { if (!mountRef.current) cancelBoards(); });
      document.removeEventListener('visibilitychange', initialize); };
  }, [refreshVisible, fetchSettings, refreshConnection, cancelBoards]);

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
      if (!initial && vmRef.current?.workspaces.length) void refreshBoth(false);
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
  }, [source, connected, authInvalidated, refreshBoth]);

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

  const workspaceInaccessible = inaccessible.has(effectiveWorkspaceId);
  const workspaceBoard = !workspaceInaccessible && vm?.boardsByWorkspace[effectiveWorkspaceId] || null;
  const boardMissing = connected && hasWorkspaces && !workspaceBoard;
  const syncDegraded = retainedWorkspaceIds.has(effectiveWorkspaceId);
  const bindingGeneration = vm?.bindingGeneration ?? settingsVm?.bindingGeneration;
  const selection = selectionGeneration.current;
  useEffect(() => {
    if (!connected || authInvalidated || workspaceInaccessible || !effectiveWorkspaceId || bindingGeneration === undefined) {
      executionScope.current = null;
      setExecution(null); setHistory(null);
      return;
    }
    const scope = { workspaceId: effectiveWorkspaceId, bindingGeneration, selection, origin: crypto.randomUUID() };
    executionScope.current = scope;
    void refreshRows('execution', false);
    void refreshHistory(false);
    return () => { executionScope.current = null; };
  }, [connected, authInvalidated, workspaceInaccessible, effectiveWorkspaceId, bindingGeneration, selection, refreshRows, refreshHistory]);
  const currentExecution = execution && connected && !authInvalidated && !workspaceInaccessible && execution.scope.workspaceId === effectiveWorkspaceId && execution.scope.bindingGeneration === bindingGeneration && execution.scope.selection === selection ? execution : null;
  const currentHistory = history && history.scope === executionScope.current && connected && !authInvalidated && !workspaceInaccessible && history.scope.workspaceId === effectiveWorkspaceId && history.scope.bindingGeneration === bindingGeneration && history.scope.selection === selection ? history : null;
  const executionStale = currentExecution?.partial !== null;
  const activeNotice = rerunNotice && rerunNotice.scope === currentExecution?.scope ? rerunNotice : null;
  const removedIds = removedByWorkspace[effectiveWorkspaceId] ?? EMPTY_REMOVALS;
  const taskIndex = useMemo(() => {
    const direct: RemoteTaskVm[] = [];
    const byIssue = new Map<string, RemoteTaskVm[]>();
    const seen = new Set<string>();
    const currentByIssue = new Map<string, RemoteTaskVm>();
    const rank = (status: string) => status === 'running' ? 3 : status === 'dispatched' ? 2 : status === 'queued' ? 1 : 0;
    const add = (task: RemoteTaskVm, live: boolean) => {
      if (task.workspaceId !== effectiveWorkspaceId || seen.has(task.id)) return;
      seen.add(task.id);
      const issue = task.issueRef?.trim();
      if (!issue) { direct.push(task); return; }
      if (live && rank(task.status) > rank(currentByIssue.get(issue)?.status ?? '')) currentByIssue.set(issue, task);
      const group = byIssue.get(issue);
      if (group) group.push(task); else byIssue.set(issue, [task]);
    };
    // Current live rows win by task ID; terminal history stays newest first. A known
    // terminal row takes precedence over an unconfirmed row from an older live read.
    const live = currentExecution?.partial ?? currentExecution?.baseline ?? [];
    live.forEach(task => add(task, true));
    currentHistory?.tasks.forEach(task => add(task, false));
    if (currentExecution?.partial) currentExecution.baseline.forEach(task => add(task, false));
    return { direct, byIssue, currentByIssue };
  }, [currentExecution, currentHistory, effectiveWorkspaceId]);
  // A removed workspace (including 403 or revoked PAT) cannot retain a view operation.
  useEffect(() => {
    if (!vm || !replacements.size) return;
    const allowed = new Set(vm.connected && !vm.authInvalidated ? vm.workspaces.map(w => w.id) : []);
    setReplacements(prev => {
      const keep = [...prev].filter(([, slot]) => allowed.has(slot.workspaceId) && !inaccessible.has(slot.workspaceId));
      return keep.length === prev.size ? prev : new Map(keep);
    });
  }, [vm, inaccessible, replacements.size]);
  const reconciledThrough = !syncDegraded && currentExecution && currentExecution.partial === null && publishedBoardRead
    && publishedBoardRead.workspaceId === effectiveWorkspaceId && publishedBoardRead.generation === bindingGeneration
    && publishedBoardRead.selection === currentExecution.scope.selection ? Math.min(publishedBoardRead.order, currentExecution.order) : 0;
  function replacementKey(issueId: string) { return JSON.stringify([bindingGeneration, effectiveWorkspaceId, issueId]); }
  function replacementBlocksCard(card: RemoteIssueVm) {
    if (!replacements.size) return false;
    const slot = replacements.get(replacementKey(card.issueId));
    // Fresh done + an unknown POST outcome permits a deliberate retry, not preparing the old ID.
    return !!slot && !(slot.unconfirmed && card.statusCategory === 'done' && reconciledThrough > slot.after);
  }
  useEffect(() => {
    if (!replacements.size || !workspaceBoard || !reconciledThrough) return;
    const visible = new Set(workspaceBoard.issues.map(issue => issue.issueId));
    const released: string[] = [];
    for (const [key, slot] of replacements) {
      if (slot.workspaceId !== effectiveWorkspaceId || slot.generation !== bindingGeneration || reconciledThrough <= slot.after) continue;
      if (!visible.has(slot.issueId) || !taskIndex.byIssue.get(slot.issueId)?.some(task => task.status === 'queued' && slot.oldIds.has(task.id))) released.push(key);
    }
    if (released.length) setReplacements(prev => {
      const next = new Map(prev);
      for (const key of released) if (next.get(key) === replacements.get(key)) next.delete(key);
      return next;
    });
  }, [workspaceBoard, reconciledThrough, replacements, effectiveWorkspaceId, bindingGeneration, taskIndex]);
  const selectedIssues = useMemo(() => {
    if (!workspaceBoard) return null;
    const cards = filterCardsByIssueKind(workspaceBoard.issues, issueKindFilter).map(card => {
      const tasks = taskIndex.byIssue.get(card.issueId) ?? [];
      // An issue has no authoritative current task once cancelled. Its old runs remain
      // available for navigation, never as evidence that a story still needs reporting.
      return { ...card, tasks, dpmsLinkPending: taskIndex.currentByIssue.get(card.issueId)?.dpmsLinkPending === true };
    });
    return filterCardsBySearch(cards, searchQuery);
  }, [workspaceBoard, issueKindFilter, searchQuery, taskIndex]);
  const selectedDirectTasks = useMemo(() => {
    const needle = searchQuery.trim().toLowerCase();
    return taskIndex.direct.filter(task => {
      const removal = removedIds.get(task.id);
      if (removal?.domain === 'execution') return false;
      if (removal && (task.status === 'completed' || task.status === 'failed') && task.projectId === removal.locator.projectId
        && task.localTaskId === removal.locator.taskId && task.runId === removal.locator.runId) return false;
      return (issueKindFilter === 'all' || task.kind === issueKindFilter) && (!needle || task.title.toLowerCase().includes(needle));
    });
  }, [taskIndex, issueKindFilter, searchQuery, removedIds]);
  const activeWorkspaceName = workspaces.find((w) => w.id === effectiveWorkspaceId)?.name ?? '';

  // Scope a user operation to its original binding and selection, including a return to the same ID.
  function actionScope() {
    const identity = binding.current;
    const generation = selectionGeneration.current;
    const scope = executionScope.current;
    return () => {
      const board = vmRef.current;
      return mountRef.current && identity === binding.current && generation === selectionGeneration.current
        && scope !== null && executionScope.current === scope && !board?.authInvalidated
        && board?.inaccessibleWorkspaceId !== scope.workspaceId;
    };
  }

  async function handlePrepareRemoteTask(task: RemoteTaskVm) {
    if (executionStale || task.status !== 'queued' || task.workspaceId !== effectiveWorkspaceId || bindingGeneration === undefined) return;
    if (task.issueRef && replacements.get(replacementKey(task.issueRef.trim()))?.oldIds.has(task.id)) return;
    const current = actionScope();
    const finishBusy = startBusy(task.id);
    setError(null);
    try {
      // claim-at-send 的只读取：拿到需求正文（pending 列表只有 thread_name，正文仅任务详情里有），
      // **不领取任务**（任务仍 queued）——只在发送时由 start_remote_conversation_run claim+start。
      // 删 chip 只清本地绑定、不触碰服务端，故此处不持有任何 lease。
      const expectedIssueId = task.issueRef?.trim() || null;
      const detail = await getRemoteTaskRequirement(task.id, task.workspaceId, bindingGeneration, expectedIssueId);
      if (!current()) return;
      const requirement = detail.requirement ?? detail.title ?? '';
      // 绑定记 source + remoteTaskId + workspaceId（决策 a/c）：source 是通用层路由键，
      // 本地工作区延迟到执行时由 composer 下拉选，不再随绑定钉死。
      // 发送时 input.projectId（下拉值）-> startRemoteConversationRun。
      // attachments 为元数据展示（输入框附件可见性）：文件本体发送时由后端用 claim 令牌下载。
      composerDraft.prefill(requirement, {
        source: vmSource ?? source,
        remoteTaskId: task.id,
        expectedIssueId,
        bindingGeneration,
        workspaceId: task.workspaceId,
        title: task.title,
        attachments: detail.attachments,
      });
      // 落 conversation-home：composer 已预填正文 + 远程绑定；本地工作区由 App 预选最近活跃，用户可改（决策 c/d）。
      onPrepareRemoteTask();
    } catch (err) {
      if (current()) setError(displayAppError(t, err));
    } finally {
      finishBusy();
    }
  }

  async function handleRerun(issueId: string) {
    if (readOnly || syncDegraded || executionStale || !currentExecution || bindingGeneration === undefined || !workspaceBoard) return;
    const key = replacementKey(issueId);
    const card = workspaceBoard.issues.find(issue => issue.issueId === issueId);
    if (!card || issuingRerun.current.has(key) || replacementBlocksCard(card)) return;
    const previous = replacements.get(key);
    issuingRerun.current.add(key);
    const oldIds = card?.statusCategory === 'done'
      ? new Set(taskIndex.byIssue.get(issueId)?.filter(task => task.status === 'queued').map(task => task.id)) : null;
    const slot = oldIds?.size ? { workspaceId: effectiveWorkspaceId, generation: bindingGeneration, issueId, oldIds, after: Infinity, unconfirmed: false } : null;
    if (slot) setReplacements(prev => new Map(prev).set(key, slot));
    let reconcileAfter: number | null = null;
    let unconfirmed = false;
    const current = actionScope();
    const finishBusy = startBusy(issueId);
    setError(null);
    const op: RerunNotice = { scope: currentExecution.scope, result: null };
    setRerunNotice(op);
    const publish = (result: RerunNotice['result'], error?: string) => {
      if (current()) setRerunNotice(owner => owner === op ? { ...op, result, error } : owner);
    };
    try {
      await rerunRemoteIssue(effectiveWorkspaceId, issueId, bindingGeneration, currentExecution.scope.origin);
      reconcileAfter = readSequence.current;
      publish('rerunAccepted');
    } catch (err) {
      if (typeof err === 'object' && err !== null && 'code' in err && err.code === 'remote.rerun-unconfirmed') {
        reconcileAfter = readSequence.current;
        unconfirmed = true;
        publish('rerunUnconfirmed');
      } else {
        publish(null, displayAppError(t, err));
      }
    } finally {
      // 202 或不明结果都只重读；绝不把重试读取变成再发 POST。
      if (current()) await refreshBoth();
      if (slot && mountRef.current) setReplacements(prev => {
        if (prev.get(key) !== slot) return prev;
        const next = new Map(prev);
        if (reconcileAfter !== null) next.set(key, { ...slot, after: reconcileAfter, unconfirmed });
        else if (previous) next.set(key, previous); // A rejected retry cannot revoke the original fence.
        else next.delete(key);
        return next;
      });
      issuingRerun.current.delete(key);
      finishBusy();
    }
  }

  // 直接任务移出（原语义）：终态行真删除本地历史；active 行纯视图过滤。
  async function handleRemoveDirectTask(task: RemoteTaskVm) {
    const terminal = task.status === 'completed' || task.status === 'failed';
    if (readOnly || (terminal ? !currentHistory || currentHistory.unavailable : executionStale) || bindingGeneration === undefined) return;
    const current = actionScope();
    if (terminal) {
      const origin = executionScope.current?.origin;
      if (!origin || !task.projectId?.trim() || !task.localTaskId?.trim() || !task.runId?.trim()) return;
      const locator = { projectId: task.projectId, taskId: task.localTaskId, runId: task.runId };
      const finishBusy = startBusy(task.id);
      setError(null);
      try {
        const removed = await removeRemoteCompletedTask(task.id, effectiveWorkspaceId, bindingGeneration, locator, origin);
        if (current()) {
          if (removed) markRemovedFromView(effectiveWorkspaceId, task.id, { domain: 'history', locator, order: readSequence.current });
          void refreshHistory();
        }
      } catch (err) {
        if (current()) setError(displayAppError(t, err));
      } finally {
        finishBusy();
      }
      return;
    }
    markRemovedFromView(effectiveWorkspaceId, task.id, { domain: 'execution', order: readSequence.current });
  }

  function markRemovedFromView(workspaceId: string, id: string, removal: Removal) {
    if (!workspaceId) return;
    setRemovedByWorkspace((prev) => {
      const current = prev[workspaceId];
      const nextSet = new Map(current ?? []);
      nextSet.set(id, removal);
      return { ...prev, [workspaceId]: nextSet };
    });
  }

  async function handleWorkspaceChange(id: string) {
    if (desired.current === id) return;
    const generation = ++selectionGeneration.current;
    cancelBoards();
    setBoardError(null);
    setBusy(null);
    desired.current = id;
    setSelectedWorkspaceId(id);
    setLoading(true);
    setError(null);
    setRetainedWorkspaceIds(new Set());
    if (vmRef.current) {
      vmRef.current = { ...vmRef.current, boardsByWorkspace: {} };
      setVm(vmRef.current);
    }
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
        {source !== 'multica' ? null : loading && !connected && !vm ? (
          <div className="flex items-center justify-center pt-13 pb-8 xl:pt-14">
            <Loader2 className="size-4 animate-spin text-muted-foreground" />
          </div>
        ) : vm === null && boardError && !hasWorkspaces ? (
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
        ) : <>
          {boardMissing && (
            <div className="flex flex-col items-center gap-3 px-3 pt-13 pb-8 text-center xl:pt-14">
              {loading && !workspaceInaccessible ? <Loader2 className="size-4 animate-spin text-muted-foreground" /> : <>
                <p className="text-sm font-medium text-sidebar-foreground">{t(workspaceInaccessible ? 'remote.taskManagement.workspaceInaccessible' : 'remote.taskManagement.syncUnavailable')}</p>
                <Button size="sm" variant="outline" disabled={refreshing} onClick={handleManualRefresh}>{t('common.retry')}</Button>
              </>}
            </div>
          )}
          {!workspaceInaccessible && effectiveWorkspaceId && (!currentHistory || currentHistory.unavailable) && <p className="px-1 pt-2 text-xs text-muted-foreground">{t(currentHistory ? 'remote.taskManagement.historyUnavailable' : 'remote.taskManagement.historyLoading')}</p>}
          {currentExecution && executionStale && <p className="px-1 pt-2 text-xs text-muted-foreground">{t('remote.taskManagement.executionUnavailable')}</p>}
          {(workspaceBoard || selectedDirectTasks.length > 0) && <RemoteTaskBoard
            key={effectiveWorkspaceId}
            issues={selectedIssues}
            directTasks={selectedDirectTasks}
            busyKey={busyKey}
            replacementBlocksCard={replacementBlocksCard}
            issueStale={syncDegraded}
            executionStale={executionStale}
            historyStale={!currentHistory || currentHistory.unavailable}
            onPrepare={(task) => void handlePrepareRemoteTask(task)}
            onRerun={(id) => void handleRerun(id)}
            onRemoveDirectTask={handleRemoveDirectTask}
            onSelectRun={onSelectRun}
          />}
        </>}

        {activeNotice?.result && <p role="status" className="px-1 pt-2 text-xs text-muted-foreground">{t(`remote.taskManagement.${activeNotice.result}`)}</p>}
        {(error || activeNotice?.error || (vm && boardError)) && <p className="px-1 pt-2 text-xs text-destructive">{error || activeNotice?.error || boardError}</p>}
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
