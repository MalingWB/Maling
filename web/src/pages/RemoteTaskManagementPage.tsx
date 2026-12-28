import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ExternalLink, Folders, Globe, Loader2, Settings, User, Wifi, WifiOff } from 'lucide-react';
import {
  getMulticaSettings, openExternalUrl, requestMulticaWorkspaceSync, setActiveMulticaWorkspace,
  subscribeRemoteSourceSettingsUpdates,
} from '@/api';
import { Page, PageHeader } from '@/components/PageScaffold';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { MulticaConnectDialog } from '@/components/conversation/MulticaConnectDialog';
import { MulticaConnectionSettingsDialog } from '@/components/conversation/MulticaConnectionSettingsDialog';
import { RemoteTaskBoard } from '@/components/conversation/RemoteTaskBoard';
import { readFailure, runScopedRead, type AccessLost } from '@/components/conversation/remoteTaskReads';
import { Button } from '@/components/ui/button';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { displayAppError } from '@/i18n';
import { RefreshSingleFlight } from '@/lib/refresh-single-flight';
import { remoteTaskSourceLabel } from '@/lib/remote-sources';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import type { MulticaSettingsVm } from '@/types';
import type { RemoteTaskExecuteTarget } from '@/components/conversation/remoteTaskDraft';

const MEMBERSHIP_INTERVAL_MS = 10_000;
const WAKE_COALESCE_MS = 1_000;

interface RemoteTaskManagementPageProps {
  onSelectRun: (projectId: string, taskId: string, runId: string, taskUuid?: string) => void;
  /** The user chose to execute a task: it becomes the home composer's draft. */
  onExecuteTask: (target: RemoteTaskExecuteTarget) => void;
}

/** Settings own membership. The entire set of readers, cursors and temporary
 * inputs below a workspace is retired in the same render as a scope change. */
export function RemoteTaskManagementPage({ onSelectRun, onExecuteTask }: RemoteTaskManagementPageProps) {
  const { t } = useTranslation();
  const readOnly = useReadOnlyExperience();
  const sourceLabel = remoteTaskSourceLabel(t, 'multica');
  const [dialog, setDialog] = useState<'connect' | 'settings' | null>(null);
  const [settings, setSettings] = useState<MulticaSettingsVm | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [expired, setExpired] = useState(false);
  const [denied, setDenied] = useState<ReadonlySet<string>>(new Set());
  const [probeId, setProbeId] = useState<string | null>(null);
  // A settings read already in progress when a denial or recovery is observed
  // cannot supersede that newer decision for the same binding.
  const accessChangedAt = useRef(0);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const [flights] = useState(() => new RefreshSingleFlight());
  const generation = useRef<number | null>(null);
  const selection = useRef(0);
  const sequence = useRef(0);
  const hiddenChange = useRef(false);
  useLayoutEffect(() => () => { ++sequence.current; ++selection.current; }, []);

  const loadSettings = useCallback(async (refresh = true) => {
    if (document.visibilityState !== 'visible') { hiddenChange.current = true; return; }
    const request = ++sequence.current;
    setPending(true);
    setError(null);
    try {
      const next = await runScopedRead(flights, 'settings', getMulticaSettings, refresh, () => sequence.current === request);
      if (sequence.current !== request) return;
      if (generation.current !== null && next.bindingGeneration < generation.current) {
        setError(t('remote.taskManagement.syncUnavailable'));
        return;
      }
      const replaced = generation.current !== next.bindingGeneration || !next.connected;
      if (replaced) {
        ++selection.current;
        generation.current = next.bindingGeneration;
        setSelectedId(null);
        setProbeId(null);
      } else {
        setSelectedId(id => next.workspaces.some(w => w.id === id) ? id : null);
        setProbeId(id => next.workspaces.some(w => w.id === id) ? id : null);
      }
      setExpired(previous => next.authInvalidated === true || (!replaced && previous));
      if (replaced || (request > accessChangedAt.current && next.inaccessibleWorkspaceIds !== undefined)) {
        setDenied(new Set(next.inaccessibleWorkspaceIds));
      }
      setSettings(next);
    } catch (cause) {
      if (sequence.current !== request) return;
      readFailure(cause, reason => {
        if (reason === 'token') setExpired(true);
        if (reason === 'workspace') setSettings(null);
      });
      setError(displayAppError(t, cause));
    } finally {
      if (sequence.current === request) setPending(false);
    }
  }, [flights, t]);

  useEventDrivenRefresh(() => { void loadSettings(); }, [subscribeRemoteSourceSettingsUpdates]);
  const connected = settings?.connected && !expired;
  useEffect(() => { void loadSettings(false); }, [loadSettings]);
  useEffect(() => {
    let lastWake = -Infinity;
    const wake = () => {
      if (document.visibilityState !== 'visible') return;
      if (hiddenChange.current) {
        hiddenChange.current = false;
        void loadSettings();
      }
      if (!connected || performance.now() - lastWake < WAKE_COALESCE_MS) return;
      lastWake = performance.now();
      // Membership discovery is best-effort even when there is no workspace yet.
      void requestMulticaWorkspaceSync().catch(() => {});
    };
    wake();
    const timer = connected ? window.setInterval(wake, MEMBERSHIP_INTERVAL_MS) : undefined;
    window.addEventListener('focus', wake);
    document.addEventListener('visibilitychange', wake);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener('focus', wake);
      document.removeEventListener('visibilitychange', wake);
    };
  }, [connected, loadSettings]);

  const workspaces = settings?.workspaces ?? [];
  const workspaceId = workspaces.find(w => w.id === selectedId)?.id
    ?? workspaces.find(w => w.id === settings?.activeWorkspaceId)?.id ?? workspaces[0]?.id;
  const onAccessLost = useCallback<AccessLost>(reason => {
    ++selection.current;
    if (reason === 'runtime') return;
    setProbeId(null);
    if (reason === 'token') { setExpired(true); return; }
    if (reason === 'workspace') {
      accessChangedAt.current = sequence.current;
      setDenied(ids => new Set(ids).add(workspaceId));
      return;
    }
    // A scoped command observed a newer binding before settings notified us.
    if (typeof reason === 'number' && generation.current !== null && reason > generation.current) {
      generation.current = reason;
      setSettings(null);
      setSelectedId(null);
      setDenied(new Set());
      setExpired(false);
      void loadSettings();
    }
  }, [workspaceId, loadSettings]);

  const acceptProbe = useCallback(() => {
    accessChangedAt.current = sequence.current;
    setDenied(previous => { const next = new Set(previous); next.delete(workspaceId); return next; });
    setProbeId(null);
  }, [workspaceId]);

  function changeWorkspace(id: string) {
    if (workspaceId === id || !workspaces.some(w => w.id === id)) return;
    const intent = ++selection.current;
    setProbeId(null);
    setSelectedId(id);
    setError(null);
    if (!readOnly) void setActiveMulticaWorkspace(id).catch(cause => {
      if (selection.current === intent) setError(displayAppError(t, cause));
    });
  }

  const picker = <Select value={workspaceId} onValueChange={changeWorkspace}>
    <SelectTrigger size="sm" data-testid="remote-board-workspace" aria-label={t('remote.taskManagement.workspace.label')}
      className="min-w-0 max-w-full flex-[1_1_9rem] gap-1.5 [&_[data-slot=select-value]]:truncate">
      <Folders className="shrink-0" /><SelectValue />
    </SelectTrigger>
    <SelectContent align="start" className="max-w-80">
      {workspaces.map(w => <SelectItem key={w.id} value={w.id} data-testid={`ws-pick-${w.id}`}
        className="[overflow-wrap:anywhere]">{w.name}</SelectItem>)}
    </SelectContent>
  </Select>;
  const platformUrl = settings?.multicaAppUrl;
  const openPlatform = t('remote.taskManagement.openPlatform', { source: sourceLabel });
  const addressSettings = t('conversation.sidebar.remoteTasks.connectionSettings');
  const account = settings?.connectedAccount?.email ?? settings?.connectedAccount?.name ?? t('remote.taskManagement.account.connected');

  return <Page flush className="flex min-w-0 flex-col">
    <PageHeader variant="integrated" icon={<Globe />} title={<span className="text-title">{t('remote.taskManagement.title')}</span>}
      actions={<div className="flex min-w-0 flex-wrap items-center gap-2 text-xs text-muted-foreground">
        <span aria-label={t('remote.taskManagement.source.label')}>{sourceLabel}</span>
        {connected && <>
          <span className="hidden max-w-44 items-center gap-1.5 sm:flex"><User className="size-3.5 shrink-0" /><span className="truncate">{account}</span></span>
          {platformUrl && <Tooltip>
            <TooltipTrigger asChild><Button size="icon" variant="ghost" className="size-7" aria-label={openPlatform}
              onClick={() => void openExternalUrl(platformUrl)}><ExternalLink /></Button></TooltipTrigger>
            <TooltipContent>{openPlatform}</TooltipContent>
          </Tooltip>}
        </>}
      </div>} />
    {connected && settings && workspaceId && (!denied.has(workspaceId) || probeId === workspaceId) ? (
      <RemoteTaskBoard key={JSON.stringify([settings.bindingGeneration, workspaceId])}
        bindingGeneration={settings.bindingGeneration} workspaceId={workspaceId} workspacePicker={picker}
        probeOnly={probeId === workspaceId} onProbeSuccess={acceptProbe}
        onSelectRun={onSelectRun} onExecuteTask={onExecuteTask} onAccessLost={onAccessLost} refreshSettings={loadSettings} />
    ) : <>
      {connected && workspaceId && <div data-testid="remote-board-toolbar" className="flex max-w-72 px-5 py-2">{picker}</div>}
      <div className="flex min-h-0 flex-1 flex-col items-center gap-3 overflow-y-auto px-5 py-12 text-center text-sm [overflow-wrap:anywhere]">
        {expired || (settings && !settings.connected) ? <>
          <WifiOff className="size-5 text-muted-foreground" />
          <p className="font-medium">{expired ? t('remote.taskManagement.authInvalidated.title') : t('conversation.sidebar.remoteTasks.emptyTitle', { source: sourceLabel })}</p>
          <p className="max-w-md text-xs text-muted-foreground">{t(expired ? 'remote.taskManagement.authInvalidated.description' : 'conversation.sidebar.remoteTasks.emptyDescription', { source: sourceLabel })}</p>
          <div className="flex items-center gap-1.5">
            <Button size="sm" variant="outline" onClick={() => setDialog('connect')}><Wifi />
              {expired ? t('remote.taskManagement.authInvalidated.reconnect') : t('conversation.sidebar.remoteTasks.connectButton', { source: sourceLabel })}
            </Button>
            <Tooltip>
              <TooltipTrigger asChild><Button size="icon" variant="ghost" className="size-7" aria-label={addressSettings}
                onClick={() => setDialog('settings')}><Settings /></Button></TooltipTrigger>
              <TooltipContent>{addressSettings}</TooltipContent>
            </Tooltip>
          </div>
        </> : !settings ? error ? <>
          <p>{t('remote.taskManagement.syncUnavailable')}</p>
          <Button size="sm" variant="outline" onClick={() => void loadSettings()}>{t('common.retry')}</Button>
        </> : <Loader2 role="status" aria-label={t('common.loading')} className="size-4 animate-spin text-muted-foreground" />
          : !workspaceId ? <>
            <Folders className="size-5 text-muted-foreground" />
            <p className="text-muted-foreground">{t('conversation.sidebar.remoteTasks.noWorkspacesBound', { source: sourceLabel })}</p>
            <Button size="sm" variant="outline" disabled={pending} onClick={() => void loadSettings()}>{t('common.refresh')}</Button>
          </> : <>
            <p role="alert">{t('remote.taskManagement.workspaceInaccessible')}</p>
            <Button size="sm" variant="outline" onClick={() => setProbeId(workspaceId)}>{t('common.retry')}</Button>
          </>}
      </div>
    </>}
    {error && <p role="alert" className="px-5 py-2 text-xs text-destructive [overflow-wrap:anywhere]">{error}</p>}
    <MulticaConnectDialog open={dialog === 'connect'} onOpenChange={open => { if (!open) setDialog(null); }}
      settingsVm={settings} sourceLabel={sourceLabel} onConnected={() => void loadSettings()} />
    <MulticaConnectionSettingsDialog open={dialog === 'settings'} onOpenChange={open => { if (!open) setDialog(null); }} settingsVm={settings} />
  </Page>;
}
