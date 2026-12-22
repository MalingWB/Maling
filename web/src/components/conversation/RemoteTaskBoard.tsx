import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, History, Loader2, MessageSquare, RotateCw } from 'lucide-react';
import { getRemoteExecutionHistory, getRemoteExecutionSummary, subscribeRemoteTaskUpdates } from '@/api';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import { cn } from '@/lib/utils';
import type {
  RemoteBoardFilter, RemoteBoardTaskVm, RemoteQueueLocator, RemoteTaskBoardQuery, RemoteTaskGroupVm, RemoteTaskVm,
} from '@/types';
import { RemotePendingSubmissions } from './RemotePendingSubmissions';
import { RemoteTaskOptions, TaskSearch } from './RemoteTaskFilters';
import { RemoteTaskPreparationSheet } from './RemoteTaskPreparationSheet';
import { mergeBoardPage, readBoardPage, type BoardWindow } from './remoteTaskBoardWindow';
import { checkBoardScope, useTaskRead, type AccessLost, type BoardScope } from './remoteTaskReads';

const FILTERS: RemoteBoardFilter[] = ['all', 'queued', 'running', 'finished'];
const ISSUE_STATES = ['backlog', 'todo', 'in_progress', 'in_review', 'blocked', 'done', 'cancelled'] as const;
const TASK_STATES = ['queued', 'dispatched', 'running', 'waiting_local_directory', 'deferred', 'completed', 'failed', 'cancelled'] as const;

type Filters = Pick<RemoteTaskBoardQuery, 'filter' | 'projectId' | 'planId' | 'search'>;
type SelectRun = (projectId: string, taskId: string, runId: string) => void;
interface PreparingTask { locator: RemoteQueueLocator; group: RemoteTaskGroupVm; task: RemoteBoardTaskVm; }
interface BoardProps extends BoardScope {
  workspacePicker: ReactNode;
  probeOnly: boolean;
  onProbeSuccess: () => void;
  onSelectRun: SelectRun;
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

function useLocalRuns(scope: BoardScope, onAccessLost: AccessLost, enabled: boolean) {
  const { state: live, load: readLive } = useTaskRead<RemoteTaskVm[]>(onAccessLost);
  const { state: history, load: readHistory } = useTaskRead<RemoteTaskVm[]>(onAccessLost);
  const [expanded, setExpanded] = useState(false);
  const refreshLive = useCallback((refresh = true) => readLive('live', () => localRuns(scope, false), refresh), [scope, readLive]);
  const refreshHistory = (refresh = true) => {
    if (live?.value && live.status !== 'error') void readHistory('history', () => localRuns(scope, true), refresh);
  };
  useEffect(() => { if (enabled) void refreshLive(false); }, [refreshLive, enabled]);
  const runs = useMemo(() => {
    const indexed = new Map<string, RemoteTaskVm>();
    for (const row of live?.value ?? []) indexed.set(row.id, row);
    for (const row of history?.value ?? []) {
      if (!indexed.has(row.id) || live?.status === 'error') indexed.set(row.id, row);
    }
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
  onAccessLost, onSelectRun, refreshSettings }: BoardProps) {
  const { t } = useTranslation();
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
  const [startedEpoch, setStartedEpoch] = useState(0);
  const [preparing, setPreparing] = useState<PreparingTask | null>(null);
  const local = useLocalRuns(scope, onAccessLost, !probeOnly);
  useLayoutEffect(() => {
    if (probeOnly && page) onProbeSuccess();
  }, [probeOnly, page, onProbeSuccess]);
  const scopedFailure = useCallback<AccessLost>(reason => {
    setPreparing(null);
    if (reason === 'runtime') invalidate();
    else onAccessLost(reason);
  }, [invalidate, onAccessLost]);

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
  const refresh = (manual: boolean) => {
    if (probeOnly || document.visibilityState !== 'visible') return;
    if (manual) refreshSettings();
    if (!manual && busy && continuation) pendingRefresh.current = true;
    else if (manual || board?.status !== 'unavailable') void firstPage(true, manual ? undefined : page);
    void local.refreshLive();
    if (local.history) local.refreshHistory();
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

  // A changed registration retires both selectors even if the runtime ID was reused.
  const registration = page && JSON.stringify([page.runtimeId, page.registrationId]);
  const [options, setOptions] = useState({ registration: '', epoch: 0 });
  useLayoutEffect(() => { if (options.epoch) retireFlights(); }, [options.epoch, retireFlights]);
  if (registration && options.registration !== registration) {
    setOptions({ registration, epoch: options.registration ? options.epoch + 1 : options.epoch });
    if (options.registration && filters.projectId !== null) {
      setFilters({ filter: filters.filter, search: filters.search, projectId: null });
    }
  }
  const matched = useMemo(() => {
    const ids = new Set<string>();
    for (const group of page?.groups ?? []) {
      for (const task of group.tasks) {
        if (task.status !== 'queued' && TASK_STATES.some(status => status === task.status)) ids.add(task.remoteTaskId);
      }
    }
    return ids;
  }, [page]);
  const failed = board?.status === 'error';
  const unavailable = board?.status === 'unavailable';
  const groupTarget = continuation?.issueId;
  // The open preparation sheet is pinned to the instance that opened it: a
  // refresh may move the task out of queued, so the sheet lives above task rows.
  useEffect(() => {
    if (!preparing) return;
    if (unavailable || (page && page.registrationId !== preparing.locator.registrationId)) setPreparing(null);
  }, [unavailable, page, preparing]);
  const onStarted = () => {
    setStartedEpoch(value => value + 1);
    void firstPage(true);
    void local.refreshLive();
  };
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
        <Button type="button" variant="ghost" size="sm" data-testid="remote-local-history" aria-expanded={local.expanded}
          disabled={!local.live?.value || (!local.expanded && local.live.status === 'error')}
          onClick={local.toggle} className="max-w-full text-xs text-muted-foreground">
          <History />{t('remote.board.history')}<ChevronDown className={cn(local.expanded && 'rotate-180')} />
        </Button>
      </div>
      <TabsContent value={filters.filter} className="flex min-h-0 min-w-0 flex-col overflow-x-hidden overflow-y-auto px-5 pb-5 text-sm [overflow-wrap:anywhere] xl:px-6">
        <RemotePendingSubmissions workspaceId={workspaceId}
          bindingGeneration={bindingGeneration} registrationId={page?.registrationId}
          refreshToken={startedEpoch} groups={page?.groups ?? []} runs={local.runs} onSelectRun={onSelectRun}
          onAccessLost={scopedFailure} />
        <LocalRuns local={local} matched={matched} onSelectRun={onSelectRun} />
        {(filters.filter === 'finished' || filters.filter === 'all') && !unavailable && <p className="pt-3 text-xs text-muted-foreground">{t('remote.board.recent')}</p>}
        {busy && !page && <p role="status" className="flex items-center justify-center gap-2 py-10 text-muted-foreground">
          <Loader2 className="size-4 animate-spin" />{t('remote.board.loading')}
        </p>}
        {((failed && !continuation) || unavailable) && <BoardError unavailable={unavailable} retry={() => void firstPage()} />}
        {page && <div key={registration} className="divide-y divide-border/60">
          {page.groups.map(group => <section key={group.issueId} data-testid={`remote-group-${group.issueId}`} className="min-w-0 py-4">
            <GroupHeader group={group} />
            {group.tasks.map(task => <TaskRow key={task.remoteTaskId} group={group} task={task} page={page}
              local={local.runs.get(task.remoteTaskId)} onSelectRun={onSelectRun} onAccessLost={scopedFailure}
              onPrepare={setPreparing} />)}
            {group.nextCursor && (failed && groupTarget === group.issueId
              ? <BoardError issueId={group.issueId} retry={() => more(group.issueId, group.nextCursor!)} />
              : <Button variant="ghost" size="sm" disabled={busy} data-testid={`remote-more-tasks-${group.issueId}`}
                  onClick={() => more(group.issueId, group.nextCursor!)} className="mt-1 text-xs text-muted-foreground">
                  {busy && groupTarget === group.issueId ? <Loader2 className="animate-spin" /> : <ChevronDown />}{t('remote.board.moreTasks')}
                </Button>)}
          </section>)}
          {!page.groups.length && !page.nextCursor && board.status === 'ready' && <p role="status" className="py-10 text-center text-muted-foreground">{t('remote.board.empty')}</p>}
        </div>}
        {page?.nextCursor && (failed && continuation && !groupTarget
          ? <BoardError retry={() => more(null, page.nextCursor!)} />
          : <Button variant="outline" size="sm" disabled={busy} data-testid="remote-more-groups" className="mx-auto mt-2"
              onClick={() => more(null, page.nextCursor!)}>
              {busy && continuation && !groupTarget ? <Loader2 className="animate-spin" /> : <ChevronDown />}{t('remote.board.moreGroups')}
            </Button>)}
      </TabsContent>
    </Tabs>
    {preparing && <RemoteTaskPreparationSheet locator={preparing.locator} group={preparing.group} task={preparing.task}
      onClose={() => setPreparing(null)} onAccessLost={scopedFailure} onStarted={onStarted} />}
  </>;
}

function BoardError({ issueId, unavailable, retry }: { issueId?: string; unavailable?: boolean; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center justify-center gap-2 py-5 text-sm">
    <p role="alert" className={unavailable ? 'text-muted-foreground' : 'text-destructive'}>{t(unavailable ? 'remote.board.unavailable' : 'remote.board.loadFailed')}</p>
    <Button size="sm" variant="outline" data-testid={issueId ? `remote-retry-tasks-${issueId}` : 'remote-board-retry'} onClick={retry}>{t('common.retry')}</Button>
  </div>;
}

function GroupHeader({ group }: { group: RemoteTaskGroupVm }) {
  const { t } = useTranslation();
  const status = ISSUE_STATES.find(item => item === group.issueStatus);
  return <header className="mb-2 space-y-1">
    <h2 className="text-sm font-semibold leading-relaxed">
      <span className="mr-2 break-all text-xs font-medium text-muted-foreground">{group.issueKey ?? group.issueId}</span>
      {group.issueTitle}
    </h2>
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
      {group.projectName && <span>{group.projectName}</span>}
      {group.planName !== undefined && <span>{group.planName ?? t('remote.board.unscheduled')}</span>}
      <span>{status ? t(`remote.taskManagement.issueStatus.${status}`) : group.issueStatus}</span>
    </div>
  </header>;
}

function TaskRow({ group, task, page, local, onSelectRun, onAccessLost, onPrepare }: {
  group: RemoteTaskGroupVm; task: RemoteBoardTaskVm; page: BoardWindow; local?: RemoteTaskVm;
  onSelectRun: SelectRun; onAccessLost: AccessLost; onPrepare: (entry: PreparingTask) => void;
}) {
  const { t } = useTranslation();
  const { workspaceId, bindingGeneration, registrationId, runtimeId } = page;
  const { remoteTaskId } = task;
  const status = TASK_STATES.find(item => item === task.status) ?? 'unknown';
  const queued = status === 'queued' && !!remoteTaskId.trim();
  return <div data-testid={`remote-task-${remoteTaskId}`} className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1.5 rounded-md px-2 py-2 hover:bg-muted/40">
    <div className="flex min-w-0 flex-[1_1_16rem] flex-wrap items-baseline gap-x-3 gap-y-1">
      <span className="min-w-0 flex-[1_1_9rem]">{task.nodeName}</span>
      {task.round > 0 && <span className="text-xs tabular-nums text-muted-foreground">{t('remote.queue.round', { round: task.round })}</span>}
      <span className="min-w-0 flex-[1_1_6rem] text-xs text-muted-foreground">{task.agentName}</span>
    </div>
    <Badge variant={status === 'failed' ? 'destructive' : 'secondary'} className="max-w-full whitespace-normal text-xs font-normal">
      {t(`remote.board.status.${status}`)}
    </Badge>
    {queued ? <Button type="button" variant="outline" size="sm" data-testid={`remote-prepare-${remoteTaskId}`} aria-haspopup="dialog"
        onClick={() => onPrepare({ locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId }, group, task })}>
        {t('remote.board.prepare')}</Button>
      : status !== 'unknown' && local && <Button type="button" size="sm" variant="ghost" data-testid={`remote-open-${remoteTaskId}`}
      onClick={() => onSelectRun(local.projectId!, local.localTaskId!, local.runId!)}><MessageSquare />{t('remote.board.openRun')}</Button>}
  </div>;
}

function LocalRuns({ local, matched, onSelectRun }: {
  local: ReturnType<typeof useLocalRuns>; matched: Set<string>; onSelectRun: SelectRun;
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
      {other.map(row => <Button key={row.id} variant="ghost" size="sm" data-testid={`remote-local-${row.id}`}
        className="flex h-auto w-full justify-start whitespace-normal py-2 text-left font-normal"
        onClick={() => onSelectRun(row.projectId!, row.localTaskId!, row.runId!)}>
        <MessageSquare className="text-muted-foreground" />{row.title}
      </Button>)}
      {expanded && history?.value?.length === 0 && <p className="text-xs text-muted-foreground">{t('remote.board.empty')}</p>}
    </section>}
  </>;
}
