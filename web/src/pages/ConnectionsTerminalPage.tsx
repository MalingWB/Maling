import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { TFunction } from 'i18next';
import { WindowAction, WindowHeader } from '@/components/workspace/WorkspaceWindowActions';
import { FileKey, MoreHorizontal, Pencil, Plug, Plus, RefreshCw, Router, Trash2, X } from 'lucide-react';
import {
  createServerConnection,
  deleteServerConnection,
  listRecentConnections,
  openDetachedWindow,
  openRemoteTerminal,
  updateServerConnection,
} from '@/api';
import { changeCandidate, refreshCandidates, useConnectionCandidates } from '@/lib/connection-candidates';
import type { ReactElement } from 'react';
import { useFeatureAvailability } from '@/lib/feature-availability';
import { Page, PageHeader } from '@/components/PageScaffold';
import { ConnectionDialog, actionErrorMessage } from '@/components/connections/ConnectionDialog';
import { Button } from '@/components/ui/button';
import { Badge } from '@/components/ui/badge';
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import type { ConnectionAuthMethod, ConnectionEnvironment, RecentConnectionVm, ServerConnectionInput, ServerConnectionVm } from '@/types';

function formatTimestamp(value?: string | null) {
  if (!value) return '--';
  try {
    return new Intl.DateTimeFormat(undefined, { dateStyle: 'short', timeStyle: 'short' }).format(new Date(value));
  } catch {
    return value;
  }
}

export function connectionEnvironmentLabel(t: TFunction, env: ConnectionEnvironment) {
  return t(env === 'test' ? 'connections.dialog.envTest' : env === 'stage' ? 'connections.dialog.envStage' : 'connections.dialog.envProd');
}

function environmentBadgeClass(env: ConnectionEnvironment) {
  if (env === 'prod') return 'bg-destructive text-destructive-foreground';
  if (env === 'stage') return 'border-amber-500/50 bg-amber-500/10 text-amber-700 dark:text-amber-400';
  return 'border-border bg-muted text-muted-foreground';
}

function authLabel(t: TFunction, method: ConnectionAuthMethod) {
  return t(method === 'publicKey' ? 'connections.management.keyAuth' : 'connections.management.passwordAuth');
}

export function ConnectionsTerminalPage({ returnAction }: { workspaceRoot?: string | null; returnAction?: ReactElement }) {
  const { t } = useTranslation();
  const { remoteConnectionsEnabled } = useFeatureAvailability();
  const connections = useConnectionCandidates(remoteConnectionsEnabled, false);
  const [recent, setRecent] = useState<RecentConnectionVm[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState(false);
  const [opening, setOpening] = useState<'idle' | 'busy' | 'failed'>('idle');
  const detach = async () => {
    if (opening === 'busy') return;
    setOpening('busy');
    try { await openDetachedWindow('connections'); setOpening('idle'); }
    catch { setOpening('failed'); }
  };
  // Save/delete errors render inside the still-open dialog (not the page body,
  // which is hidden behind it) and persist until the user dismisses them — they
  // must never auto-clear or be silently replaced ("flashes and disappears").
  const [dialogError, setDialogError] = useState<string | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState<ServerConnectionVm | null>(null);
  const [dialog, setDialog] = useState<{ editing: ServerConnectionVm | null } | null>(null);
  const requestIdRef = useRef(0);

  const load = useCallback((recentOnly = false) => {
    if (!remoteConnectionsEnabled) return;
    const requestId = ++requestIdRef.current;
    setLoading(true);
    setLoadError(false);
    return Promise.all([recentOnly ? undefined : refreshCandidates(), listRecentConnections()])
      .then(([, nextRecent]) => {
        if (requestId !== requestIdRef.current) return;
        setRecent(nextRecent);
      })
      .catch(() => {
        if (requestId === requestIdRef.current) setLoadError(true);
      })
      .finally(() => {
        if (requestId === requestIdRef.current) setLoading(false);
      });
  }, [remoteConnectionsEnabled]);

  useEffect(() => {
    void load();
  }, [load]);

  const saveConnection = async (input: ServerConnectionInput) => {
    setSaving(true);
    setDialogError(null);
    try {
      const saved = dialog?.editing ? await updateServerConnection(dialog.editing.id, input) : await createServerConnection(input);
      changeCandidate(saved.id, saved);
      setDialog(null);
      await load(true);
    } catch (error) {
      setDialogError(actionErrorMessage(t, error));
    } finally {
      setSaving(false);
    }
  };

  const confirmDelete = async () => {
    if (!deleting) return;
    setSaving(true);
    setDeleteError(null);
    try {
      await deleteServerConnection(deleting.id);
      changeCandidate(deleting.id, null);
      setDeleting(null);
      await load(true);
    } catch (error) {
      setDeleteError(actionErrorMessage(t, error));
    } finally {
      setSaving(false);
    }
  };

  // 修复15前端：最近连接一键重连——用后端给的 connectionRef 打开同一连接的
  // 新终端会话。提交中的条目显示 spinner 并禁用，防止重复点击开出多个会话。
  // C-8（评审 round 1）：单飞是**全局**的（一个在途重连阻塞其他条目），所以
  // 所有重连按钮都应在在途期间禁用——旧实现只禁用被点的条目，其他条目可点
  // 但函数静默 return，用户没有反馈。成功也补一条可见提示（此前只清错误）。
  const [reconnectingRef, setReconnectingRef] = useState<string | null>(null);
  // C-3（评审 round 2）：重连失败此前写入 dialogError，而该错误位只在
  // ConnectionDialog 打开时才渲染——重连从不打开弹窗，错误就永久不可见。
  // 改用独立的页面级错误位：出现在最近连接区块，可手动关闭。
  const [reconnectError, setReconnectError] = useState<string | null>(null);
  const [reconnectNotice, setReconnectNotice] = useState<string | null>(null);
  const reconnectRecent = async (entry: RecentConnectionVm) => {
    if (!entry.connectionRef || reconnectingRef) return;
    setReconnectingRef(entry.connectionRef);
    setReconnectError(null);
    setReconnectNotice(null);
    try {
      await openRemoteTerminal(entry.connectionRef);
      // C-8：成功必须有可见反馈——重连不切换页面（会话在终端面板里），
      // 没有提示时用户无法判断点击是否生效。
      setReconnectNotice(t('connections.recent.reconnectOpened'));
    } catch (error) {
      setReconnectError(actionErrorMessage(t, error));
    } finally {
      setReconnectingRef(null);
    }
  };

  // Remote connections are intranet-only. On external/public channels the
  // sidebar entry is hidden, but guard the page too in case it is reached by URL.
  if (!remoteConnectionsEnabled) {
    return (
      <Page flush>
        {returnAction ? (
          <WindowHeader detached title={t('connections.management.title')} icon={<Plug className="size-4" />}>{returnAction}</WindowHeader>
        ) : <PageHeader variant="integrated" icon={<Plug />} title={<span className="text-title">{t('terminal.panelTitle')}</span>} />}
        <div className="flex min-h-0 flex-1 items-center justify-center px-6">
          <p className="text-sm text-muted-foreground">{t('connections.management.disableNotice')}</p>
        </div>
      </Page>
    );
  }

  const title = t('connections.management.title');
  const count = <span className="text-sm font-normal text-muted-foreground">{connections.length}</span>;
  const actions = <>
    <Button size="sm" className="h-8 gap-1.5" onClick={() => setDialog({ editing: null })}>
      <Plus className="size-3.5" />{t('connections.management.create')}
    </Button>
    <Tooltip>
      <TooltipTrigger asChild>
        <Button variant="ghost" size="icon" className="size-8" onClick={() => void load()} disabled={loading} aria-label={t('connections.management.refresh')}>
          <RefreshCw className="size-3.5" />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{t('connections.management.refresh')}</TooltipContent>
    </Tooltip>
    {returnAction ?? <WindowAction action="open" busy={opening === 'busy'} onAction={detach} />}
  </>;
  return (
    <Page flush className="flex flex-col">
      {returnAction ? (
        <WindowHeader detached title={title} icon={<Plug className="size-4" />}>{count}{actions}</WindowHeader>
      ) : <PageHeader variant="integrated" icon={<Plug />} title={<span className="text-title">{title}</span>} badges={count} actions={actions} />}

      <div className="flex min-h-0 flex-1 flex-col">
        <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-6 pt-4">
        {opening === 'failed' && <p role="alert" className="mb-3 text-sm text-destructive">{t('workspace.windows.failed')}</p>}
        {loadError ? <p className="mb-3 text-sm text-destructive">{t('connections.management.loadFailed')}</p> : null}
        {loading && connections.length === 0 ? (
          <div className="border-y border-border/60 py-12 text-center text-sm text-muted-foreground">{t('connections.management.loading')}</div>
        ) : null}
        {!loading && !loadError && connections.length === 0 ? (
          <div className="border-y border-border/60 py-14 text-center">
            <p className="text-sm text-muted-foreground">{t('connections.management.empty')}</p>
            <Button size="sm" className="mt-4 h-8 gap-1.5" onClick={() => setDialog({ editing: null })}>
              <Plus className="size-3.5" />{t('connections.management.create')}
            </Button>
          </div>
        ) : null}
        {connections.length > 0 ? (
          <section className="w-full min-w-0">
            <div className="hidden grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_minmax(0,0.9fr)_minmax(0,0.8fr)_auto_2rem] items-center gap-4 border-b border-border/60 px-3 pb-3 text-xs text-muted-foreground md:grid">
              <span>{t('connections.management.columns.name')}</span>
              <span>{t('connections.management.columns.host')}</span>
              <span>{t('connections.management.columns.username')}</span>
              <span>{t('connections.management.columns.env')}</span>
              <span>{t('connections.management.columns.credential')}</span>
              <span />
            </div>
            <div className="divide-y divide-border/60">
              {connections.map((connection) => (
                <div key={connection.id} className="grid grid-cols-[minmax(0,1fr)_2rem] items-center gap-3 px-3 py-4 md:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_minmax(0,0.9fr)_minmax(0,0.8fr)_auto_2rem] md:gap-4">
                  <div className="flex min-w-0 items-center gap-3">
                    <span className="flex size-8 shrink-0 items-center justify-center rounded-md bg-foreground/10 text-foreground">
                      {connection.authMethod === 'publicKey' ? <FileKey className="size-4" /> : <Router className="size-4" />}
                    </span>
                    <div className="min-w-0">
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="truncate text-sm font-medium">{connection.name}</span>
                        {connection.jumpRef ? (
                          <Badge variant="outline" className="shrink-0 gap-1">
                            <Router className="size-3" />
                            {connection.jumpMissing ? t('connections.management.jumpMissing') : connection.jumpLabel ?? t('connections.management.jumpMarker')}
                          </Badge>
                        ) : null}
                      </div>
                      <div className="mt-1 truncate text-xs text-muted-foreground">{authLabel(t, connection.authMethod)}<span className="md:hidden"> · {connection.username}@{connection.host}:{connection.port}</span></div>
                    </div>
                  </div>
                  <div className="hidden min-w-0 text-xs text-muted-foreground md:block">{connection.host}:{connection.port}</div>
                  <div className="hidden min-w-0 truncate text-xs text-foreground md:block">{connection.username}</div>
                  <div className="hidden md:block">
                    <Badge className={environmentBadgeClass(connection.env)}>{connectionEnvironmentLabel(t, connection.env)}</Badge>
                  </div>
                  <div className="hidden text-xs md:block">
                    {connection.credentialRef
                      ? <span className="text-foreground">{t('connections.management.credentialSaved')}</span>
                      : <span className="text-muted-foreground">{t('connections.management.credentialMissing')}</span>}
                  </div>
                  <div>
                    <DropdownMenu>
                      <DropdownMenuTrigger asChild>
                        <Button variant="ghost" size="icon" className="size-8" aria-label={t('connections.management.more')}><MoreHorizontal className="size-4" /></Button>
                      </DropdownMenuTrigger>
                      <DropdownMenuContent align="end">
                        <DropdownMenuItem onClick={() => setDialog({ editing: connection })}><Pencil className="size-4" />{t('connections.management.edit')}</DropdownMenuItem>
                        <DropdownMenuItem className="text-destructive focus:text-destructive" onClick={() => setDeleting(connection)}><Trash2 className="size-4" />{t('connections.management.delete')}</DropdownMenuItem>
                      </DropdownMenuContent>
                    </DropdownMenu>
                  </div>
                </div>
              ))}
            </div>
          </section>
        ) : null}

        <section data-testid="recent-connections" className="mt-6 w-full min-w-0">
          <div className="flex items-center justify-between border-b border-border/60 pb-2">
            <h2 className="text-sm font-medium text-foreground">{t('connections.recent.title')}</h2>
          </div>
          {/* C-3：重连失败用页面级错误位展示（弹窗未必打开），手动关闭。
              R3F-3（评审 round 3）：data-testid 结构化锚点——测试不再依赖
              i18n key 回显文本（接线修复后即碎）。 */}
          {reconnectError ? (
            <div data-testid="reconnect-error" className="mt-3 flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 px-3 py-2 text-sm text-destructive">
              <span className="min-w-0 flex-1">{reconnectError}</span>
              <button type="button" onClick={() => setReconnectError(null)} aria-label={t('connections.dialog.dismissError')} data-testid="reconnect-error-dismiss" className="shrink-0 rounded p-0.5 hover:bg-destructive/10">
                <X className="size-3.5" />
              </button>
            </div>
          ) : null}
          {/* C-8：重连成功的可见反馈（页面不切换，没有提示用户无法判断点击生效）。
              F4-6（评审 round 4）：role=status + aria-live 让屏幕阅读器播报；
              关闭按钮用专用文案，不再复用「关闭错误」。 */}
          {reconnectNotice ? (
            <div
              data-testid="reconnect-notice"
              role="status"
              aria-live="polite"
              className="mt-3 flex items-start gap-2 rounded-md border border-emerald-500/40 bg-emerald-500/5 px-3 py-2 text-sm text-emerald-700 dark:text-emerald-400"
            >
              <span className="min-w-0 flex-1">{reconnectNotice}</span>
              <button type="button" onClick={() => setReconnectNotice(null)} aria-label={t('connections.recent.dismissNotice')} data-testid="reconnect-notice-dismiss" className="shrink-0 rounded p-0.5 hover:bg-emerald-500/10">
                <X className="size-3.5" />
              </button>
            </div>
          ) : null}
          {recent.length === 0 ? (
            <p className="py-6 text-center text-sm text-muted-foreground">{t('connections.recent.empty')}</p>
          ) : (
            <div className="divide-y divide-border/60">
              {recent.map((entry, index) => (
                <div key={`${entry.host}-${entry.username}-${index}`} className="flex items-center justify-between gap-3 px-1 py-3 text-sm">
                  <div className="flex min-w-0 items-center gap-3">
                    <span className="size-2 shrink-0 rounded-full bg-primary/70" />
                    <div className="min-w-0">
                      <div className="truncate text-foreground">{entry.host}</div>
                      <div className="mt-0.5 truncate text-xs text-muted-foreground">{entry.username} · <Badge className={environmentBadgeClass(entry.env)}>{connectionEnvironmentLabel(t, entry.env)}</Badge></div>
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-3">
                    <span className="text-xs text-muted-foreground">{formatTimestamp(entry.lastConnectedAt)}</span>
                    {/* 修复15前端：可重连条目点击后用 connectionRef 打开同一连接的新会话；
                        连接已删除（reconnectable=false）保持纯文本不可点击。 */}
                    {entry.reconnectable && entry.connectionRef ? (
                      <Button
                        variant="ghost"
                        size="sm"
                        className="h-6 gap-1 px-2 text-xs"
                        // C-8：单飞是全局的——任何重连在途时所有条目都禁用，
                        // 与 `reconnectRecent` 的早退保持同一语义。
                        // F4-7（评审 round 4）：被阻塞的条目用 aria-label 说明
                        // 原因（不用原生 title——项目契约禁止 Button 透传 title）。
                        disabled={reconnectingRef !== null}
                        aria-label={
                          reconnectingRef !== null && reconnectingRef !== entry.connectionRef
                            ? t('connections.recent.reconnectBusy')
                            : t('connections.recent.reconnect')
                        }
                        data-testid="reconnect-button"
                        onClick={() => void reconnectRecent(entry)}
                      >
                        {reconnectingRef === entry.connectionRef ? <RefreshCw className="size-3 animate-spin" /> : null}
                        {t('connections.recent.reconnect')}
                      </Button>
                    ) : (
                      <span data-testid="reconnect-not-reconnectable" className="text-xs text-muted-foreground">{t('connections.recent.notReconnectable')}</span>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </section>
        </div>
      </div>

      {dialog ? (
        <ConnectionDialog
          t={t}
          editing={dialog.editing}
          connections={connections}
          saving={saving}
          errorMessage={dialogError}
          onDismissError={() => setDialogError(null)}
          onSave={(input) => void saveConnection(input)}
          onClose={() => { setDialog(null); setDialogError(null); }}
        />
      ) : null}

      <AlertDialog open={Boolean(deleting)} onOpenChange={(open) => { if (!open && !saving) { setDeleting(null); setDeleteError(null); } }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t('connections.management.deleteTitle')}</AlertDialogTitle>
            <AlertDialogDescription>{t('connections.management.deleteDescription')}</AlertDialogDescription>
          </AlertDialogHeader>
          {deleteError ? (
            <div className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 px-3 py-2 text-sm text-destructive">
              <span className="min-w-0 flex-1">{deleteError}</span>
              <button type="button" onClick={() => setDeleteError(null)} aria-label={t('connections.dialog.dismissError')} className="shrink-0 rounded p-0.5 hover:bg-destructive/10">
                <X className="size-3.5" />
              </button>
            </div>
          ) : null}
          <AlertDialogFooter>
            <AlertDialogCancel disabled={saving}>{t('connections.management.cancel')}</AlertDialogCancel>
            <AlertDialogAction disabled={saving} className="bg-destructive text-destructive-foreground hover:bg-destructive/90" onClick={(event) => {
              event.preventDefault();
              void confirmDelete();
            }}>{t('connections.management.confirmDelete')}</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Page>
  );
}
