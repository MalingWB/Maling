import { Check, Loader2, Plug, Plus } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ensureCandidates, useConnectionCandidates } from '@/lib/connection-candidates';
import { DropdownMenuItem, DropdownMenuSub, DropdownMenuSubTrigger } from '@/components/ui/dropdown-menu';
import { ComposerSearchBody, ComposerSubContentFrame, matchesComposerQuery } from './ComposerMenuSearch';
import type { ConnectionRefVm } from '@/types';

export type ConnectionLabel = Pick<ConnectionRefVm, 'id' | 'name'>;
export type ComposerConnectionBinding =
  | { kind: 'draft'; selected: ConnectionLabel | null; onSelect: (connection: ConnectionLabel | null) => void }
  | { kind: 'run'; connections: readonly ConnectionRefVm[]; onAttach?: (id: string) => Promise<void>; onRemove?: (id: string) => Promise<void> };

interface ConnectionMenuProps {
  binding: ComposerConnectionBinding;
  onCreate: () => void;
  saved?: ConnectionLabel;
}

export function ConnectionChoices({ binding, onCreate, saved }: ConnectionMenuProps) {
  const { t } = useTranslation();
  const candidates = useConnectionCandidates(true, false);
  const [loadStatus, setLoadStatus] = useState<'loading' | 'ready' | 'error'>(saved ? 'ready' : 'loading');
  const [attempt, setAttempt] = useState(0);
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let current = true;
    void ensureCandidates().then(
      () => { if (current) setLoadStatus('ready'); },
      () => { if (current) setLoadStatus('error'); },
    );
    return () => { current = false; };
  }, [attempt]);

  const bound = binding.kind === 'run' ? binding.connections : [];
  const ids = new Set(bound.map(row => row.id));
  const combined = [...bound, ...candidates.filter(row => !ids.has(row.id))];
  const newest = saved && combined.find(row => row.id === saved.id);
  const choices = newest ? [newest, ...combined.filter(row => row.id !== newest.id)] : combined;
  return <ComposerSearchBody footer={(binding.kind === 'draft' || binding.onAttach) &&
    <DropdownMenuItem disabled={loadStatus === 'loading' || pending !== null} onSelect={onCreate}>
      <Plus />{t('connections.management.create')}
    </DropdownMenuItem>}>{query => {
    const needle = query.toLocaleLowerCase();
    const matches = choices.filter(row => matchesComposerQuery(needle, row.name, `${row.username}@${row.host}:${row.port}`));
    return <>
    {saved && <div role="status" className="px-2 py-1.5 text-xs text-muted-foreground break-words">
      {t('acp.connectionSaved', { name: saved.name })}
    </div>}
    {loadStatus === 'loading' && <DropdownMenuItem disabled><Loader2 className="animate-spin" />{t('connections.management.loading')}</DropdownMenuItem>}
    {loadStatus === 'error' && <DropdownMenuItem onSelect={event => {
      event.preventDefault(); setLoadStatus('loading'); setAttempt(value => value + 1);
    }}>{t('connections.management.loadFailed')} · {t('common.retry')}</DropdownMenuItem>}
    {loadStatus === 'ready' && !matches.length && <DropdownMenuItem disabled>{t(query ? 'common.noResults' : 'connections.management.empty')}</DropdownMenuItem>}
    {matches.map(row => {
      const checked = binding.kind === 'draft' ? binding.selected?.id === row.id : ids.has(row.id);
      const mutate = binding.kind === 'run' && (checked ? binding.onRemove : binding.onAttach);
      return <DropdownMenuItem key={row.id} role="menuitemcheckbox" aria-checked={checked}
        disabled={pending !== null || (binding.kind === 'run' && !mutate)} onSelect={event => {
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
        {pending === row.id ? <Loader2 className="animate-spin" /> : checked && <Check />}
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
