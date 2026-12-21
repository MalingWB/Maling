import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { MoreHorizontal, SquareTerminal } from 'lucide-react';
import { closeTerminalSession, listTerminalSessions } from '@/api';
import { TerminalView } from './TerminalView';
import { sessionLabel } from './sessionModel';
import { Button } from '@/components/ui/button';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { WindowAction, WindowHeader } from '@/components/workspace/WorkspaceWindowActions';
import type { TerminalSessionVm } from '@/types';

export function DetachedTerminal({ sessionId, onReturn, returning }: {
  sessionId: string; onReturn: () => void; returning: boolean;
}) {
  const { t } = useTranslation();
  const [session, setSession] = useState<TerminalSessionVm | null>();
  const [confirm, setConfirm] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let live = true;
    void listTerminalSessions().then(rows => {
      if (live) setSession(rows.find(row => row.sessionId === sessionId) ?? null);
    }, () => { if (live) setSession(null); });
    return () => { live = false; };
  }, [sessionId]);

  const title = session ? [...new Set([session.label?.trim(), sessionLabel(t, session, 0)].filter(Boolean))].join(' · ') : t('terminal.panelTitle');
  const stop = async () => {
    if (!session || stopping || returning) return;
    setStopping(true);
    setFailed(false);
    try {
      await closeTerminalSession(session.sessionId);
      setSession(null);
      setConfirm(false);
      onReturn();
    } catch { setFailed(true); } finally { setStopping(false); }
  };
  return <>
    <WindowHeader detached title={title} icon={<SquareTerminal className="size-4 shrink-0" />}>
      {session && <DropdownMenu>
        <Tooltip><TooltipTrigger asChild><DropdownMenuTrigger asChild>
          <Button variant="ghost" size="icon" className="size-8" disabled={returning || stopping} data-terminal-actions aria-label={t('roundDetail.moreActions')}>
            <MoreHorizontal className="size-4" />
          </Button>
        </DropdownMenuTrigger></TooltipTrigger><TooltipContent>{t('roundDetail.moreActions')}</TooltipContent></Tooltip>
        <DropdownMenuContent align="end"><DropdownMenuItem variant="destructive" onSelect={() => { setFailed(false); setConfirm(true); }}>{t('terminal.close')}</DropdownMenuItem></DropdownMenuContent>
      </DropdownMenu>}
      <WindowAction action="return" busy={returning} disabled={stopping} onAction={onReturn} />
    </WindowHeader>
    <AlertDialog open={confirm} onOpenChange={open => { if (!stopping) setConfirm(open); }}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle className="break-all">{t('terminal.close')} · {title}</AlertDialogTitle>
          <AlertDialogDescription>{t('terminal.stopProcess')}</AlertDialogDescription>
        </AlertDialogHeader>
        {failed && <p role="alert" className="text-sm text-destructive">{t('terminal.failed.io')}</p>}
        <AlertDialogFooter>
          <AlertDialogCancel disabled={stopping}>{t('common.cancel')}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" disabled={stopping} onClick={event => { event.preventDefault(); void stop(); }}>
            {t(stopping ? 'common.loading' : 'terminal.close')}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
    <div className="min-h-0 flex-1 bg-background">
      {session === null ? <div className="flex h-full items-center justify-center px-4 text-sm text-muted-foreground">{t('terminal.detachedSessionNotFound')}</div> : <TerminalView sessionId={sessionId} active />}
    </div>
  </>;
}
