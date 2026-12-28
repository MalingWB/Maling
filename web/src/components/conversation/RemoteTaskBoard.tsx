import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { CalendarDays, ChevronDown, Folder, History, Loader2, MessageSquare, Repeat2, RotateCw, UserRound, Zap } from 'lucide-react';
import {
  getRemoteExecutionHistory, getRemoteExecutionSummary, subscribeRemoteTaskUpdates,
} from '@/api';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import { useStableCallbacks } from '@/hooks/use-stable-callbacks';
import { cn } from '@/lib/utils';
import type {
  RemoteBoardFilter, RemoteBoardTaskVm, RemoteQueueExecution, RemoteQueuePreviewVm, RemoteTaskBoardQuery, RemoteTaskGroupVm, RemoteTaskVm,
} from '@/types';
import { LocalPendingSection, PendingBadge, PendingEntryView, type PendingActions } from './LocalPendingList';
import { RemoteTaskOptions, TaskSearch } from './RemoteTaskFilters';
import { RemoteAutoExecuteSheet } from './RemoteAutoExecuteSheet';
import { RemoteIssueProgress } from './RemoteIssueProgress';
import { RemoteDeliveryActions, rowRun } from './RemoteDeliveryActions';
import { RemoteTaskPreviewSheet } from './RemoteTaskPreviewSheet';
import { remoteIssueTitle, remoteTaskName, type RemoteTaskExecuteTarget } from './remoteTaskDraft';
import { mergeBoardPage, readBoardPage, type BoardWindow } from './remoteTaskBoardWindow';
import { checkBoardScope, useTaskRead, type AccessLost, type BoardScope } from './remoteTaskReads';
import { useLocalPending, type PendingEntry, type PendingScope, type Registration } from './useLocalPending';

const FILTERS: RemoteBoardFilter[] = ['all', 'queued', 'running', 'finished'];
const ISSUE_STATES = ['backlog', 'todo', 'in_progress', 'in_review', 'blocked', 'done', 'cancelled'] as const;
const TASK_TONES = {
  queued: 'bg-gold-emphasis/10 text-gold-emphasis',
  dispatched: 'bg-gold-running/10 text-gold-running',
  running: 'bg-gold-running/10 text-gold-running',
  waiting_local_directory: 'bg-gold-warning/10 text-gold-warning',
  deferred: 'bg-gold-warning/10 text-gold-warning',
  completed: 'bg-muted text-muted-foreground',
  failed: 'bg-gold-danger/10 text-gold-danger',
  cancelled: 'bg-muted text-muted-foreground',
} as const;
const TASK_STATES = Object.keys(TASK_TONES) as (keyof typeof TASK_TONES)[];

type Filters = Pick<RemoteTaskBoardQuery, 'filter' | 'projectId' | 'planId' | 'search'>;
type SelectRun = (projectId: string, taskId: string, runId: string, taskUuid?: string) => void;
type RowAction = (task: RemoteBoardTaskVm, intent: 'preview' | 'execute') => void;
type Panel = { registration: Registration } & (
  | { kind: 'preview' | 'execute'; query: string; issueId: string; remoteTaskId: string; round: number; gate: RemoteQueueExecution }
  | { kind: 'auto' }
);

function executionGate(task: RemoteBoardTaskVm, page: BoardWindow): RemoteQueueExecution {
  return task.isNodeTask === false ? 'node' : page.execution ?? 'ready';
}
interface BoardProps extends BoardScope {
  workspacePicker: ReactNode;
  probeOnly: boolean;
  onProbeSuccess: () => void;
  onSelectRun: SelectRun;
  /** The user chose to execute the task: it becomes the home composer's draft. */
  onExecuteTask: (target: RemoteTaskExecuteTarget) => void;
  onAccessLost: AccessLost;
  refreshSettings: () => void;
}

async function localRuns(scope: BoardScope, history: boolean) {
  const summary = await (history ? getRemoteExecutionHistory : getRemoteExecutionSummary)(scope.workspaceId);
  checkBoardScope(scope, summary);
  if (!summary.syncComplete) throw { code: 'multica.auth-failed' };
  return summary.tasks.filter(row => row.workspaceId === scope.workspaceId && row.id.trim()
    && row.projectId?.trim() && row.localTaskId?.trim() && row.runId?.trim());
}

// Listing every field is required: a field missing here would stop updating the view.
const RUN_FIELDS = {
  id: true, issueRef: true, status: true, workspaceId: true, title: true,
  lastActivityAt: true, localTaskId: true, runId: true, projectId: true, kind: true,
} as const satisfies Record<keyof RemoteTaskVm, true>;
const RUN_KEYS = Object.keys(RUN_FIELDS) as (keyof RemoteTaskVm)[];

/** A re-read summary hands back new objects for unchanged runs. Keep the
 * previous ones, and the previous array when nothing changed at all. */
function retainRuns(
  previous: readonly RemoteTaskVm[] | undefined,
  next: readonly RemoteTaskVm[] | undefined,
): readonly RemoteTaskVm[] | undefined {
  if (!next) return undefined;
  if (!previous || previous.length !== next.length) return next;
  let changed = false;
  const rows = next.map((row, index) => {
    const kept = previous[index];
    if (RUN_KEYS.every(field => kept[field] === row[field])) return kept;
    changed = true;
    return row;
  });
  return changed ? rows : previous;
}

function useLocalRuns(scope: BoardScope, onAccessLost: AccessLost, enabled: boolean) {
  const { state: live, load: readLive } = useTaskRead<RemoteTaskVm[]>(onAccessLost);
  const { state: history, load: readHistory } = useTaskRead<RemoteTaskVm[]>(onAccessLost);
  const [expanded, setExpanded] = useState(false);
  const refreshLive = useCallback((refresh = true) => readLive('live', () => localRuns(scope, false), refresh), [scope, readLive]);
  const refreshHistory = (refresh = true) => {
    if (live?.value && live.status !== 'error') void readHistory('history', () => localRuns(scope, true), refresh);
  };
  useEffect(() => { if (enabled) void refreshLive(false); }, [refreshLive, enabled]);
  // The last inputs and their index: consumers keep the same map across a
  // refresh that reports the same runs.
  const retained = useRef<{ live?: readonly RemoteTaskVm[]; history?: readonly RemoteTaskVm[]; failed: boolean;
    runs: ReadonlyMap<string, RemoteTaskVm> }>({ failed: false, runs: new Map() });
  const runs = useMemo(() => {
    const failed = live?.status === 'error';
    const liveRows = retainRuns(retained.current.live, live?.value);
    const historyRows = retainRuns(retained.current.history, history?.value);
    if (liveRows === retained.current.live && historyRows === retained.current.history && failed === retained.current.failed) {
      return retained.current.runs;
    }
    const indexed = new Map<string, RemoteTaskVm>();
    for (const row of liveRows ?? []) indexed.set(row.id, row);
    for (const row of historyRows ?? []) {
      if (!indexed.has(row.id) || failed) indexed.set(row.id, row);
    }
    retained.current = { live: liveRows, history: historyRows, failed, runs: indexed };
    return indexed;
  }, [live, history]);
  return { runs, live, history, expanded, refreshLive, refreshHistory,
    toggle() {
      if (!expanded && !history?.value) refreshHistory(false);
      setExpanded(!expanded);
    },
  };
}

export function RemoteTaskBoard({ workspacePicker, workspaceId, bindingGeneration, probeOnly, onProbeSuccess,
  onAccessLost: accessLost, onSelectRun: selectRun, onExecuteTask: executeTask, refreshSettings }: BoardProps) {
  const { t } = useTranslation();
  // The application re-renders on every task update and passes new functions;
  // rows and the pending views still receive callbacks with one identity.
  const { onAccessLost, onSelectRun, onExecuteTask } = useStableCallbacks({ onAccessLost: accessLost, onSelectRun: selectRun, onExecuteTask: executeTask });
  const scope = useMemo(() => ({ workspaceId, bindingGeneration }), [workspaceId, bindingGeneration]);
  const [filters, setFilters] = useState<Filters>({ filter: 'all', projectId: null, search: '' });
  const query = useMemo(() => ({ ...scope, filter: filters.filter, projectId: filters.projectId,
    ...(filters.planId !== undefined && { planId: filters.planId }), search: filters.search, cursor: null, issueId: null,
  }), [scope, filters]);
  const key = JSON.stringify(query);
  const { state, load, invalidate, retireFlights } = useTaskRead<BoardWindow>(onAccessLost);
  const board = state?.key === key ? state : undefined;
  const page = board?.value;
  const busy = !board || board.status === 'loading';
  const [continuation, setContinuation] = useState<RemoteTaskBoardQuery | null>(null);
  const local = useLocalRuns(scope, onAccessLost, !probeOnly);
  useLayoutEffect(() => {
    if (probeOnly && page) onProbeSuccess();
  }, [probeOnly, page, onProbeSuccess]);
  const [panel, setPanel] = useState<Panel | null>(null);
  const scopedFailure = useCallback<AccessLost>(reason => {
    setPanel(null);
    if (reason === 'runtime') invalidate();
    else onAccessLost(reason);
  }, [invalidate, onAccessLost]);

  // Remote filters do not change local scope. Registration replacement does, even if
  // the same runtime id was reused. During a workspace access probe only B1 may be read.
  const [options, setOptions] = useState<{ identity: Registration | null; epoch: number; localOnly?: boolean }>({ identity: null, epoch: 0 });
  useLayoutEffect(() => { if (options.epoch) retireFlights(); }, [options.epoch, retireFlights]);
  const unavailable = board?.status === 'unavailable';
  const identity = probeOnly || unavailable ? null : options.identity;
  // A transport error on the first board page does not revoke access to local deliveries.
  // An explicit denial still unmounts this board; a lost runtime retires its readers.
  if (unavailable && (options.identity || options.localOnly)) setOptions({ identity: null, epoch: options.epoch + 1 });
  if (!probeOnly && board?.status === 'error' && !options.identity && !options.localOnly) {
    setOptions({ ...options, localOnly: true });
  }
  if (page && (page.runtimeId !== options.identity?.runtimeId || page.registrationId !== options.identity?.registrationId)) {
    setOptions({ identity: { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId },
      epoch: options.identity ? options.epoch + 1 : options.epoch });
    if (options.identity && filters.projectId !== null) {
      setFilters({ filter: filters.filter, search: filters.search, projectId: null });
    }
  }
  const active = !probeOnly && !unavailable && Boolean(identity || options.localOnly);
  // First pages complete independently. Pin the first validated answer synchronously so a
  // second answer from another runtime cannot be combined with it in the same render batch.
  const pin = useRef(identity);
  useLayoutEffect(() => { pin.current = identity; }, [identity, options.epoch]);
  const { accept } = useStableCallbacks({
    accept(next: Registration) {
      if (pin.current) {
        if (pin.current.runtimeId !== next.runtimeId || pin.current.registrationId !== next.registrationId) {
          throw { code: 'multica.runtime-offline' };
        }
        return;
      }
      pin.current = next;
      setOptions(previous => ({ ...previous, identity: next }));
    },
  });
  // Establishing the initial pin does not invalidate local reads; only a replacement does.
  const pendingScope = useMemo<PendingScope | null>(() => active ? {
    ...scope, get registration() { return pin.current; }, accept,
  } : null, [scope, active, options.epoch, accept]);
  const pending = useLocalPending(pendingScope, scopedFailure);
  // Only the server knows whether a task matches its project, plan and search.
  // Join filtered pages by stable task ID; never infer a match from the local workspace.
  const filtered = filters.projectId !== null || filters.planId !== undefined || !!filters.search;
  const showLocalRuns = !filtered && filters.filter !== 'queued';
  const checkingPending = filters.filter === 'queued' && Object.values(pending.pages).some(({ view }) =>
    !view || (view.reading && !view.chunks.length));
  const visible = useMemo(() => {
    if (!page) return [];
    return page.groups.map(group => {
      const tasks = filters.filter !== 'queued' ? group.tasks : group.tasks.filter(task =>
        task.needsAttention || pending.byTask.has(task.remoteTaskId) || (task.status === 'queued'
          && !(task.autoExecute && group.projectId && group.autoExecutable && executionGate(task, page) === 'ready')));
      return { group, tasks };
    }).filter(({ group, tasks }) => tasks.length || group.nextCursor);
  }, [page, filters.filter, pending.byTask]);
  const [expandedIssue, setExpandedIssue] = useState<string | null>(null);
  if (expandedIssue && !visible.some(({ group }) => group.issueId === expandedIssue)) setExpandedIssue(null);
  const taskIndex = useMemo(() => {
    const index = new Map<string, { group: RemoteTaskGroupVm; task: RemoteBoardTaskVm }>();
    for (const { group, tasks } of visible) {
      for (const task of tasks) index.set(task.remoteTaskId, { group, task });
    }
    return index;
  }, [visible]);
  const pendingActions = useStableCallbacks<PendingActions>({
    handled(entry) {
      if (pending.byTask.get(entry.item.remoteTaskId) === entry) pending.settle(entry);
    },
    onAccessLost: scopedFailure,
  });
  const selected = panel && panel.kind !== 'auto' ? taskIndex.get(panel.remoteTaskId) : undefined;
  // An intent belongs to a queued round, not the row object replaced by a title or session update.
  if (panel && (panel.registration !== identity || (panel.kind !== 'auto' && (
    panel.query !== key || !page || selected?.task.status !== 'queued' || selected.group.issueId !== panel.issueId
    || selected.task.round !== panel.round || executionGate(selected.task, page) !== panel.gate)))) setPanel(null);
  const { selectTask, executeFromPreview } = useStableCallbacks({
    selectTask(task: RemoteBoardTaskVm, kind: 'preview' | 'execute') {
      const target = taskIndex.get(task.remoteTaskId);
      if (!identity || !page || task.status !== 'queued' || target?.task !== task) return;
      const gate = executionGate(task, page);
      if (kind === 'execute' && gate !== 'ready') return;
      setPanel({ kind, registration: identity, query: key, issueId: target.group.issueId,
        remoteTaskId: task.remoteTaskId, round: task.round, gate });
    },
    executeFromPreview(preview: RemoteQueuePreviewVm) {
      if (!selected || !page || !identity || preview.execution !== 'ready' || executionGate(selected.task, page) !== 'ready'
        || preview.registrationId !== identity.registrationId || selected.task.remoteTaskId !== preview.remoteTaskId) return;
      setPanel(null);
      onExecuteTask({ preview, ...selected });
    },
  });

  const firstPage = useCallback((refresh = false, retained?: BoardWindow) => {
    setContinuation(null);
    return load(key, () => readBoardPage(query), refresh, {
      flightKey: key, merge: result => mergeBoardPage(query, result, retained),
    });
  }, [load, key, query]);
  useEffect(() => { void firstPage(); }, [firstPage]);

  function more(issueId: string | null, cursor: string) {
    if (!page || busy) return;
    const next = { ...query, issueId, cursor, registrationId: page.registrationId };
    setContinuation(next);
    void load(key, () => readBoardPage(next), false, {
      flightKey: JSON.stringify(next), merge: result => mergeBoardPage(next, result, page),
    });
  }

  const pendingRefresh = useRef(false);
  const refresh = (explicit: boolean) => {
    if (probeOnly || document.visibilityState !== 'visible') return;
    if (explicit) refreshSettings();
    if (!explicit && busy && continuation) pendingRefresh.current = true;
    else if (explicit || board?.status !== 'unavailable') void firstPage(true, explicit ? undefined : page);
    void local.refreshLive();
    if (local.history) local.refreshHistory();
    pending.refresh();
  };
  useEffect(() => {
    if (!busy && pendingRefresh.current) {
      pendingRefresh.current = false;
      if (board?.status === 'ready') void firstPage(true, page);
    }
  }, [busy, board, firstPage, page]);
  const wake = useRef(refresh);
  useLayoutEffect(() => { wake.current = refresh; });
  useEffect(() => {
    const show = () => { if (document.visibilityState === 'visible') wake.current(false); };
    document.addEventListener('visibilitychange', show);
    return () => document.removeEventListener('visibilitychange', show);
  }, []);
  const historyChanged = useRef(() => {});
  useLayoutEffect(() => {
    historyChanged.current = () => {
      if (document.visibilityState === 'visible' && local.history) local.refreshHistory();
    };
  });
  useEventDrivenRefresh(() => refresh(false), [notify => subscribeRemoteTaskUpdates((_, id) => {
    if (id === undefined) notify();
    else if (id === workspaceId) historyChanged.current();
  })]);

  const failed = board?.status === 'error';
  const groupTarget = continuation?.issueId;
  const matched = useMemo(() => {
    const ids = new Set(pending.byTask.keys());
    for (const [id, { task }] of taskIndex) {
      if (TASK_STATES.some(status => status === task.status)) ids.add(id);
    }
    return ids;
  }, [taskIndex, pending.byTask]);
  // Only B1 can recheck a refusal. Keep its first page mounted when the gate
  // opens; options, local reads and task actions are not part of the probe.
  if (probeOnly) return <>
    <div data-testid="remote-board-toolbar" className="flex max-w-72 px-5 py-2">{workspacePicker}</div>
    {busy ? <p role="status" className="py-10 text-center text-sm text-muted-foreground">{t('remote.board.loading')}</p>
      : !page && <BoardError unavailable={unavailable} retry={() => void firstPage()} />}
  </>;
  return <>
    <div data-testid="remote-board-toolbar" className="flex min-w-0 shrink-0 flex-wrap items-center gap-2 px-5 py-2 xl:px-6">
      {workspacePicker}
      {!unavailable && <>
        <RemoteTaskOptions key={`project:${options.epoch}`} scope={scope} registrationId={page?.registrationId}
          value={filters.projectId ?? undefined} onAccessLost={scopedFailure}
          onChange={projectId => setFilters(({ filter, search }) => ({ filter, search, projectId: projectId ?? null }))} />
        <RemoteTaskOptions key={JSON.stringify([options.epoch, filters.projectId])} scope={scope} registrationId={page?.registrationId}
          projectId={filters.projectId} value={filters.planId} onAccessLost={scopedFailure}
          onChange={planId => setFilters(({ filter, search, projectId }) => ({ filter, search, projectId,
            ...(planId !== undefined && { planId }) }))} />
      </>}
      <TaskSearch onSearch={search => setFilters(prev => prev.search === search ? prev : { ...prev, search })} />
      <Tooltip>
        <TooltipTrigger asChild><Button size="icon" variant="outline" className="size-8" disabled={busy}
          onClick={() => refresh(true)} aria-label={t('common.refresh')}><RotateCw className={cn(busy && 'animate-spin')} /></Button></TooltipTrigger>
        <TooltipContent>{t('common.refresh')}</TooltipContent>
      </Tooltip>
    </div>
    <Tabs value={filters.filter} onValueChange={filter => setFilters(prev => ({ ...prev, filter: filter as RemoteBoardFilter }))}
      className="min-h-0 min-w-0 flex-1 gap-0">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-x-4 gap-y-1 border-b border-border/60 px-5 pb-1 xl:px-6">
        <TabsList variant="line" className="max-w-full flex-wrap group-data-[orientation=horizontal]/tabs:h-auto">
          {FILTERS.map(filter => <TabsTrigger key={filter} value={filter} data-testid={`remote-filter-${filter}`}>
            {t(`remote.board.filter.${filter}`)}
          </TabsTrigger>)}
        </TabsList>
        <div className="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-1">
          {!unavailable && <Button type="button" variant="ghost" size="sm" aria-haspopup="dialog" data-testid="remote-auto-settings"
            className="max-w-full text-xs" disabled={!identity || !!panel}
            onClick={() => identity && setPanel({ kind: 'auto', registration: identity })}>
            <Zap className="size-3.5" />{t('remote.auto.title')}
          </Button>}
          {showLocalRuns && <Button type="button" variant="ghost" size="sm" data-testid="remote-local-history" aria-expanded={local.expanded}
            disabled={!local.live?.value || (!local.expanded && local.live.status === 'error')}
            onClick={local.toggle} className="max-w-full text-xs text-muted-foreground">
            <History className="size-3.5" />{t('remote.board.history')}<ChevronDown className={cn('size-3.5', local.expanded && 'rotate-180')} />
          </Button>}
        </div>
      </div>
      <TabsContent value={filters.filter} className="flex min-h-0 min-w-0 flex-col overflow-x-hidden overflow-y-auto px-5 pb-5 text-sm [overflow-wrap:anywhere] xl:px-6">
        {pendingScope && <LocalPendingSection pending={pending} actions={pendingActions} registration={identity}
          displayed={taskIndex} runs={local.runs} onSelectRun={onSelectRun} showUnmatched={!filtered} />}
        {showLocalRuns && <LocalRuns local={local} matched={matched} onSelectRun={onSelectRun}
          registration={identity} actions={pendingActions} />}
        {(filters.filter === 'finished' || filters.filter === 'all') && !unavailable && <p className="pt-3 text-xs text-muted-foreground">{t('remote.board.recent')}</p>}
        {busy && !page && <p role="status" className="flex items-center justify-center gap-2 py-10 text-muted-foreground">
          <Loader2 className="size-4 animate-spin" />{t('remote.board.loading')}
        </p>}
        {((failed && !continuation) || unavailable) && <BoardError unavailable={unavailable} retry={() => void firstPage()} />}
        {page && identity && <div key={identity.registrationId} className="divide-y divide-border/60">
          {visible.map(({ group, tasks }) => <section key={group.issueId} data-testid={`remote-group-${group.issueId}`} className="@container min-w-0 py-5">
            <div className="mb-3 flex min-w-0 flex-wrap items-start justify-between gap-x-3 gap-y-1">
              <GroupHeader group={group} />
              <RemoteIssueProgress open={expandedIssue === group.issueId} onSelect={setExpandedIssue}
                completedRead={!continuation && board?.status === 'ready' ? board : undefined}
                locator={{ ...identity, issueId: group.issueId }} onAccessLost={scopedFailure} />
            </div>
            {tasks.length > 0 && <div className="ml-1.5 min-w-0 divide-y divide-border/40 border-l border-border/70 pl-2 @2xl:ml-3 @2xl:grid @2xl:grid-cols-[minmax(0,1fr)_auto_auto] @2xl:pl-3">
              {tasks.map(task => <TaskRow key={task.remoteTaskId} task={task} issueTitle={remoteIssueTitle(group)} registration={identity}
                local={local.runs.get(task.remoteTaskId)} onSelectRun={onSelectRun} gate={executionGate(task, page)}
                onSelectTask={selectTask} executing={panel?.kind === 'execute' && selected?.task === task}
                pending={pending.byTask.get(task.remoteTaskId)} pendingActions={pendingActions} />)}
            </div>}
            {group.nextCursor && (failed && groupTarget === group.issueId
              ? <BoardError issueId={group.issueId} retry={() => more(group.issueId, group.nextCursor!)} />
              : <Button variant="ghost" size="sm" disabled={busy} data-testid={`remote-more-tasks-${group.issueId}`}
                  onClick={() => more(group.issueId, group.nextCursor!)} className="mt-1 text-xs text-muted-foreground">
                  {busy && groupTarget === group.issueId ? <Loader2 className="animate-spin" /> : <ChevronDown />}{t('remote.board.moreTasks')}
                </Button>)}
          </section>)}
          {!visible.length && !page.nextCursor && board.status === 'ready' && !checkingPending && (filtered || !pending.byTask.size)
            && <p role="status" className="py-10 text-center text-muted-foreground">{t('remote.board.empty')}</p>}
        </div>}
        {page?.nextCursor && (failed && continuation && !groupTarget
          ? <BoardError retry={() => more(null, page.nextCursor!)} />
          : <Button variant="outline" size="sm" disabled={busy} data-testid="remote-more-groups" className="mx-auto mt-2"
              onClick={() => more(null, page.nextCursor!)}>
              {busy && continuation && !groupTarget ? <Loader2 className="animate-spin" /> : <ChevronDown />}{t('remote.board.moreGroups')}
            </Button>)}
      </TabsContent>
    </Tabs>
    {panel?.kind === 'auto' ? <RemoteAutoExecuteSheet
      scope={scope} registrationId={panel.registration.registrationId} initialProjectId={filters.projectId}
      autoNegotiated={page?.autoNegotiated}
      onClose={() => setPanel(null)} onSaved={() => void firstPage(true)} onAccessLost={scopedFailure} />
      : selected && panel && page && <RemoteTaskPreviewSheet
        key={JSON.stringify([panel.registration.registrationId, selected.task.remoteTaskId])}
        locator={{ ...panel.registration, remoteTaskId: selected.task.remoteTaskId }} group={selected.group} task={selected.task}
        intent={panel.kind} gate={executionGate(selected.task, page)} onClose={() => setPanel(null)}
        onAccessLost={scopedFailure} onExecute={executeFromPreview} />}
  </>;
}

function BoardError({ issueId, unavailable, retry }: { issueId?: string; unavailable?: boolean; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center justify-center gap-2 py-5 text-sm">
    <p role="alert" className={unavailable ? 'text-muted-foreground' : 'text-destructive'}>{t(unavailable ? 'remote.board.unavailable' : 'remote.board.loadFailed')}</p>
    <Button size="sm" variant="outline" data-testid={issueId ? `remote-retry-tasks-${issueId}` : 'remote-board-retry'} onClick={retry}>{t('common.retry')}</Button>
  </div>;
}

const GroupHeader = memo(function GroupHeader({ group }: { group: RemoteTaskGroupVm }) {
  const { t } = useTranslation();
  const status = ISSUE_STATES.find(item => item === group.issueStatus);
  return <header className="min-w-0 flex-[1_1_16rem] space-y-1.5">
    <h2 className="text-base font-semibold leading-6">
      {group.issueKey && <span className="mr-2.5 break-all text-xs font-medium tabular-nums text-muted-foreground">{group.issueKey}</span>}
      {remoteIssueTitle(group)}
    </h2>
    <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted-foreground">
      {group.projectName && <span className="inline-flex min-w-0 items-center gap-1.5"><Folder className="size-3.5 shrink-0" />{group.projectName}</span>}
      {group.planName !== undefined && <span className="inline-flex min-w-0 items-center gap-1.5"><CalendarDays className="size-3.5 shrink-0" />{group.planName ?? t('remote.board.unscheduled')}</span>}
      <span className="inline-flex min-w-0 items-center gap-1.5">
        <span className="size-1.5 shrink-0 rounded-full bg-current opacity-60" />
        {group.issueStatusName ?? (status ? t(`remote.taskManagement.issueStatus.${status}`) : group.issueStatus)}
      </span>
    </div>
  </header>;
});

/** Rows receive only what their own render reads. A background refresh keeps
 * the objects of rows it did not change, so the memo below skips them. */
const TaskRow = memo(function TaskRow({ task, issueTitle, registration, local, onSelectRun, onSelectTask, executing, gate,
  pending, pendingActions }: {
  task: RemoteBoardTaskVm; issueTitle: string; registration: Registration; local?: RemoteTaskVm;
  onSelectRun: SelectRun; onSelectTask: RowAction; executing: boolean; gate: RemoteQueueExecution;
  pending?: PendingEntry; pendingActions: PendingActions;
}) {
  const { t } = useTranslation();
  const { remoteTaskId, localRun } = task;
  const title = remoteTaskName(t, task, issueTitle);
  const status = TASK_STATES.find(item => item === task.status) ?? 'unknown';
  const queued = status === 'queued' && !!remoteTaskId.trim();
  const run = rowRun(localRun, pending, status === 'unknown' ? undefined : local);
  const active = localRun ? status === 'running' || status === 'dispatched' : local?.status === 'running';
  return <div data-testid={`remote-task-${remoteTaskId}`}
    className="col-span-full grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-2 px-2 py-2.5 @2xl:grid-cols-subgrid">
    <div className="min-w-0 space-y-1">
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        <h3 className="min-w-0 text-sm font-medium leading-5">{title}</h3>
        {task.needsAttention && !pending && <PendingBadge tone="attention">{t('remote.auto.attention')}</PendingBadge>}
      </div>
      {(task.round > 0 || task.agentName) && <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
        {task.round > 0 && <span className="inline-flex items-center gap-1 tabular-nums">
          <Repeat2 className="size-3.5 shrink-0" />{t('remote.queue.round', { round: task.round })}</span>}
        {task.agentName && <span className="inline-flex min-w-0 items-center gap-1">
          <UserRound className="size-3.5 shrink-0" />{task.agentName}</span>}
      </div>}
      {queued && gate !== 'ready' && <p className="text-xs text-muted-foreground">{t(`remote.queue.execution.${gate}`)}</p>}
    </div>
    <Badge variant="ghost" className={cn('max-w-full justify-self-end whitespace-normal text-xs font-medium',
      status === 'unknown' ? 'text-muted-foreground' : TASK_TONES[status],
    )}>
      {t(`remote.board.status.${status}`)}
    </Badge>
    {(queued || run || pending) && <div className="col-span-full flex min-w-0 flex-wrap items-center justify-end gap-2 empty:hidden @2xl:col-span-1">
      {queued && <>
        <Button type="button" variant="outline" size="sm" data-testid={`remote-preview-${remoteTaskId}`} aria-haspopup="dialog"
          onClick={() => onSelectTask(task, 'preview')}>{t('remote.board.preview')}</Button>
        <Button type="button" size="sm" data-testid={`remote-execute-${remoteTaskId}`} disabled={executing || gate !== 'ready'}
          aria-busy={executing} onClick={() => onSelectTask(task, 'execute')}>
          {executing && <Loader2 className="animate-spin" />}{t('remote.board.execute')}</Button>
      </>}
      <RemoteDeliveryActions registration={registration} remoteTaskId={remoteTaskId} run={run}
        localDeliveryRevision={localRun && task.localDeliveryRevision} pending={pending} active={active} actions={pendingActions} />
      {run && <Button type="button" size="sm" variant="link" data-testid={`remote-open-${remoteTaskId}`}
        aria-label={`${t('remote.board.openRun')} · ${title}`} className="text-foreground"
        onClick={() => onSelectRun(...run)}><MessageSquare className="size-3.5" />{t('remote.board.openRun')}</Button>}
    </div>}
    {pending && <div data-testid={`local-pending-item-${remoteTaskId}`}
      className="col-span-full flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1.5">
      <PendingEntryView entry={pending} registration={registration} actions={pendingActions} />
    </div>}
  </div>;
});

function LocalRuns({ local, matched, onSelectRun, registration, actions }: {
  local: ReturnType<typeof useLocalRuns>; matched: Set<string>; onSelectRun: SelectRun;
  registration: Registration | null; actions: PendingActions;
}) {
  const { t } = useTranslation();
  const { live, history, expanded, runs } = local;
  const liveIds = new Set(live?.value?.map(task => task.id));
  const other = [...runs.values()].filter(task => !matched.has(task.id) && (expanded || liveIds.has(task.id)));
  return <>
    {live?.status === 'error' && <p role="alert" className="pt-2 text-xs text-destructive">{t('remote.taskManagement.executionUnavailable')}</p>}
    {expanded && history?.status === 'loading' && <p role="status" className="pt-2 text-xs text-muted-foreground">{t('remote.taskManagement.historyLoading')}</p>}
    {expanded && history?.status === 'error' && <div className="flex flex-wrap items-center gap-2 pt-2 text-xs">
      <p role="alert" className="text-destructive">{t('remote.taskManagement.historyUnavailable')}</p>
      <Button size="sm" variant="outline" onClick={() => local.refreshHistory()}>{t('common.retry')}</Button>
    </div>}
    {(other.length > 0 || (expanded && history?.status === 'ready')) && <section className="border-b border-border/60 py-3">
      <h2 className="mb-1 text-xs font-medium text-muted-foreground">{t(expanded ? 'remote.board.history' : 'remote.board.local')}</h2>
      {other.map(row => <div key={row.id} className="flex min-w-0 flex-wrap items-center gap-2 py-2">
        <span className="min-w-0 flex-[1_1_12rem] break-words">{row.title}</span>
        {registration && liveIds.has(row.id) && <RemoteDeliveryActions registration={registration} remoteTaskId={row.id}
          run={rowRun(undefined, undefined, row)} active actions={actions} />}
        <Button variant="ghost" size="sm" data-testid={`remote-local-${row.id}`}
          onClick={() => onSelectRun(row.projectId!, row.localTaskId!, row.runId!)}>
          <MessageSquare />{t('remote.board.openRun')}
        </Button>
      </div>)}
      {expanded && history?.value?.length === 0 && <p className="text-xs text-muted-foreground">{t('remote.board.empty')}</p>}
    </section>}
  </>;
}
