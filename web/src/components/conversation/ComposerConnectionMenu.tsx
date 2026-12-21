import { Check, Loader2, Plug, Plus } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { listServerConnections, listTerminalSessions, openRemoteTerminal, subscribeTerminalEvents } from '@/api';
import { connectionRef, matchesConversationTerminal, sameConnectionSpec, terminalFailedMessage } from '@/components/terminal/sessionModel';
import { DropdownMenuItem, DropdownMenuSub, DropdownMenuSubTrigger } from '@/components/ui/dropdown-menu';
import { ComposerSearchBody, ComposerSubContentFrame, matchesComposerQuery } from './ComposerMenuSearch';
import type { ComposerTerminalScope, ConnectionRefVm, ConnectionRunLocatorVm, ServerConnectionVm, TerminalSessionVm } from '@/types';

export type ConnectionLabel = Pick<ConnectionRefVm, 'id' | 'name'>;
export type ComposerConnectionBinding =
  | { kind: 'draft'; projectId: string; selected: ConnectionLabel | null; onSelect: (connection: ConnectionLabel | null) => void }
  | { kind: 'run'; origin: ConnectionRunLocatorVm; connections: readonly ConnectionRefVm[]; onAttach?: (id: string) => Promise<void>; onRemove?: (id: string) => Promise<void> };

interface ConnectionMenuProps {
  binding: ComposerConnectionBinding;
  onCreate: (connections: ServerConnectionVm[]) => void;
  saved?: SavedConnectionList;
}

export interface SavedConnectionList {
  newest: ServerConnectionVm;
  rows: ServerConnectionVm[];
}

export function ConnectionChoices(props: ConnectionMenuProps) {
  const binding = props.binding;
  const scope: ComposerTerminalScope = binding.kind === 'draft'
    ? { kind: 'draft', projectId: binding.projectId } : { kind: 'run', origin: binding.origin };
  return <ScopedConnectionChoices key={JSON.stringify(scope)} {...props} scope={scope} />;
}

function ScopedConnectionChoices({ binding, onCreate, saved, scope }: ConnectionMenuProps & { scope: ComposerTerminalScope }) {
  const { t } = useTranslation();
  const [available, setAvailable] = useState<ServerConnectionVm[] | 'error' | null>(saved?.rows ?? null);
  const [attempt, setAttempt] = useState(0);
  const [sessions, setSessions] = useState<TerminalSessionVm[] | 'error' | null>(null);
  const refresh = useRef<() => void>(() => {});
  // The failure event may beat the open response, or the first list snapshot.
  // Correlate by session ID in both orders, never by the selected row alone.
  const opening = useRef<{ sessionId?: string; id: string; failure?: { sessionId: string; code: string } } | null>(null);
  const [failure, setFailure] = useState<{ id: string; code: string } | null>(null);
  useEffect(() => {
    let disposed = false;
    let reading = false;
    let dirty = false;
    let current: TerminalSessionVm[] = [];
    let unlisten: (() => void) | undefined;
    // Only this open submenu observes the bounded terminal list. Ignore
    // output traffic and coalesce state changes during snapshot reads.
    const load = async () => {
      if (disposed) return;
      if (reading) { dirty = true; return; }
      reading = true;
      do {
        dirty = false;
        try {
          current = await listTerminalSessions();
          if (!disposed && !dirty) setSessions(current);
        } catch { if (!disposed && !dirty) setSessions('error'); }
      } while (!disposed && dirty);
      reading = false;
    };
    refresh.current = load;
    void subscribeTerminalEvents(event => {
      if (disposed || event.event === 'output') return;
      if (event.event === 'failed') {
        const failed = current.find(row => row.sessionId === event.sessionId);
        const spec = failed?.conversation?.connection;
        const request = opening.current;
        if (failed && spec && matchesConversationTerminal(failed, scope, spec)) {
          setFailure({ id: spec.id, code: event.code });
        } else if (request?.sessionId === event.sessionId) {
          setFailure({ id: request.id, code: event.code });
        } else if (request && !request.sessionId) {
          request.failure = { sessionId: event.sessionId, code: event.code };
        }
      }
      void load();
    }).then(stop => {
      if (disposed) { stop(); return; }
      unlisten = stop;
      void load();
    }).catch(() => { if (!disposed) setSessions('error'); });
    return () => { disposed = true; unlisten?.(); };
  }, [attempt]);
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (saved) return;
    let current = true;
    listServerConnections().then(rows => { if (current) setAvailable(rows); })
      .catch(() => { if (current) setAvailable('error'); });
    return () => { current = false; };
  }, [attempt, saved]);

  const rows = Array.isArray(available) ? available : [];
  const servers = new Map(rows.map(row => [row.id, row]));
  const configurations = new Map(rows.map(row => [row.id, connectionRef(row, row.jumpRef ? servers.get(row.jumpRef) : undefined)]));
  const bound = binding.kind === 'run' ? binding.connections : [];
  const ids = new Set(bound.map(row => row.id));
  const combined = [...bound, ...Array.from(configurations.values()).filter(row => !ids.has(row.id))];
  const newest = saved && configurations.get(saved.newest.id);
  const choices = newest ? [newest, ...combined.filter(row => row.id !== newest.id)] : combined;
  return <ComposerSearchBody footer={(binding.kind === 'draft' || binding.onAttach) &&
    <DropdownMenuItem disabled={available === null || pending !== null} onSelect={() => onCreate(Array.isArray(available) ? available : [])}>
      <Plus />{t('connections.management.create')}
    </DropdownMenuItem>}>{query => {
    const needle = query.toLocaleLowerCase();
    const matches = choices.filter(row => matchesComposerQuery(needle, row.name, `${row.username}@${row.host}:${row.port}`));
    return <>
    {saved && <div role="status" className="px-2 py-1.5 text-xs text-muted-foreground break-words">
      {t('acp.connectionSaved', { name: saved.newest.name })}
    </div>}
    {(available === null || sessions === null) && <DropdownMenuItem disabled><Loader2 className="animate-spin" />{t('connections.management.loading')}</DropdownMenuItem>}
    {(available === 'error' || sessions === 'error') && <DropdownMenuItem onSelect={event => {
      event.preventDefault(); if (!saved) setAvailable(null); setSessions(null); setAttempt(value => value + 1);
    }}>{t('connections.management.loadFailed')} · {t('common.retry')}</DropdownMenuItem>}
    {Array.isArray(available) && !matches.length && <DropdownMenuItem disabled>{t(query ? 'common.noResults' : 'connections.management.empty')}</DropdownMenuItem>}
    {matches.map(row => {
      const checked = binding.kind === 'draft' ? binding.selected?.id === row.id : ids.has(row.id);
      const mutate = binding.kind === 'run' && (checked ? binding.onRemove : binding.onAttach);
      const current = configurations.get(row.id);
      const valid = current && sameConnectionSpec(current, row);
      const live = valid && Array.isArray(sessions) ? sessions.find(session => matchesConversationTerminal(session, scope, row)) : undefined;
      const ready = live?.status === 'Connected';
      const busy = live?.status === 'Connecting' || live?.status === 'AwaitingAuth' || pending === row.id;
      const canConnect = !ready && !busy && Array.isArray(sessions) && Array.isArray(available)
        && valid && (binding.kind === 'draft' || !!binding.onAttach);
      const status = ready ? t('connections.reference.connected')
        : live?.status === 'AwaitingAuth' ? t('terminal.awaitingAuth')
          : busy ? t('terminal.connecting')
            : checked && !valid ? t('connections.reference.remove')
              : failure?.id === row.id ? terminalFailedMessage(t, failure.code)
              : t(checked ? 'connections.recent.reconnect' : 'connections.reference.connect');
      return <DropdownMenuItem key={row.id} role="menuitemcheckbox" aria-checked={checked}
        disabled={pending !== null || busy || (!checked && !ready && !canConnect) || (binding.kind === 'run' && !mutate)} onSelect={event => {
          if (canConnect) {
            event.preventDefault();
            if (opening.current && !opening.current.sessionId) return;
            opening.current = { id: row.id };
            setError(null); setFailure(null); setPending(row.id);
            void Promise.resolve().then(() => openRemoteTerminal(row.id, scope)).then(session => {
              const request = opening.current;
              if (!request) return;
              request.sessionId = session.sessionId;
              if (request.failure?.sessionId === session.sessionId) {
                setFailure({ id: row.id, code: request.failure.code });
              }
            }).catch(reason => {
              opening.current = null;
              setFailure({ id: row.id, code: reason?.code ?? 'terminal.connection-lost' });
            }).finally(() => {
              setPending(null); refresh.current();
            });
            return;
          }
          if (binding.kind === 'draft') { binding.onSelect(checked ? null : { id: row.id, name: row.name }); return; }
          event.preventDefault();
          if (!mutate || pending !== null) return;
          setPending(row.id); setError(null);
          void mutate(row.id).catch(() => setError(checked ? 'connections.reference.removeFailed' : 'connections.reference.attachFailed'))
            .finally(() => setPending(null));
        }}>
        <span className="min-w-0 flex-1">
          <span className="block truncate">{row.name}</span>
          <span className="block truncate text-xs text-muted-foreground">{row.username}@{row.host}:{row.port}</span>
          {ids.has(row.id) && <span className="block truncate text-xs text-muted-foreground">
            {t(row.env === 'prod' ? 'connections.dialog.envProd' : row.env === 'stage' ? 'connections.dialog.envStage' : 'connections.dialog.envTest')}
            {' · '}{t(row.authMethod === 'publicKey' ? 'connections.dialog.authPublicKey' : 'connections.dialog.authPassword')}
            {row.jumpRef && ` · ${row.jumpRef}`}
          </span>}
        </span>
        {Array.isArray(sessions) && <span data-connection-status={live?.status ?? 'offline'}
          className="flex max-w-[45%] items-center gap-1 break-words text-xs">
          {busy && !ready ? <Loader2 className="size-3 animate-spin" /> : ready &&
            <span className="size-2 shrink-0 rounded-full bg-emerald-500" />}
          {status}
        </span>}
        {checked && <Check />}
      </DropdownMenuItem>;
    })}
    {error && <div className="px-2 py-1 text-xs text-destructive" role="alert">{t(error)}</div>}
    </>;
  }}</ComposerSearchBody>;
}

export function ComposerConnectionMenu({ docked, ...props }: ConnectionMenuProps & { docked?: boolean }) {
  const { t } = useTranslation();
  return <DropdownMenuSub>
    <DropdownMenuSubTrigger><Plug />{t('connections.reference.attach')}</DropdownMenuSubTrigger>
    <ComposerSubContentFrame docked={docked}><ConnectionChoices {...props} /></ComposerSubContentFrame>
  </DropdownMenuSub>;
}
