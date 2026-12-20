import { Check, Loader2, Plug, X } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import type { ComposerConnectionBinding, ConnectionLabel } from './ComposerConnectionMenu';

function BoundConnection({ row, disabled, remove }: {
  row: ConnectionLabel; disabled: boolean; remove?: () => void | Promise<void>;
}) {
  const { t } = useTranslation();
  const [state, setState] = useState<'idle' | 'removing' | 'error'>('idle');
  const action = `${t('connections.reference.remove')}: ${row.name}`;
  return <>
    <Tooltip><TooltipTrigger asChild>
      <span data-composer-connection-chip={row.id} className="flex h-8 min-w-0 max-w-52 items-center gap-1.5 rounded-lg bg-muted/55 px-2 text-xs">
        <Plug className="size-3.5 shrink-0 text-muted-foreground" /><span className="truncate">{row.name}</span>
        {remove && <Button type="button" size="icon" variant="ghost" className="-mr-1 size-5 shrink-0"
          disabled={disabled || state === 'removing'} aria-label={action} data-prompt-input-interactive="true"
          onClick={async () => {
            setState('removing');
            try { await remove(); setState('idle'); } catch { setState('error'); }
          }}>{state === 'removing' ? <Loader2 className="size-3 animate-spin" /> : <X className="size-3" />}</Button>}
      </span>
    </TooltipTrigger><TooltipContent className="max-w-72 break-all">{row.name}</TooltipContent></Tooltip>
    {state === 'error' && <span role="alert" className="text-xs text-destructive">{t('connections.reference.removeFailed')}</span>}
  </>;
}

export function useComposerConnectionContext(scope: string, binding: ComposerConnectionBinding | undefined, disabled: boolean) {
  const { t } = useTranslation();
  const [receipt, setReceipt] = useState<(ConnectionLabel & { scope: string }) | null>(null);
  const bound = binding?.kind === 'run' ? binding.connections : binding?.selected ? [binding.selected] : [];
  const showReceipt = receipt && binding && receipt.scope === scope && !bound.some(row => row.id === receipt.id);
  if (receipt && !showReceipt) setReceipt(null);
  return {
    onSaved: (row: ConnectionLabel) => setReceipt({ ...row, scope }),
    content: !binding || (!showReceipt && !bound.length) ? null : <>
      {bound.map(row => <BoundConnection key={row.id} row={row} disabled={disabled}
        remove={binding.kind === 'draft' ? () => binding.onSelect(null)
          : binding.onRemove ? () => binding.onRemove!(row.id) : undefined} />)}
      {showReceipt && <div className="flex min-w-0 max-w-full items-center gap-1.5 px-1 text-xs text-muted-foreground">
        <Check className="size-3.5 shrink-0" />
        <span role="status" className="min-w-0 break-all">{t('acp.connectionSaved', { name: receipt.name })}</span>
        <Tooltip><TooltipTrigger asChild><Button type="button" variant="ghost" size="icon" className="size-5 shrink-0"
          aria-label={t('common.close')} data-prompt-input-interactive="true" onClick={() => setReceipt(null)}><X className="size-3" /></Button>
        </TooltipTrigger><TooltipContent>{t('common.close')}</TooltipContent></Tooltip>
      </div>}
    </>,
  };
}
