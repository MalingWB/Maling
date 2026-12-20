import { useEffect, useState, type ReactNode } from 'react';
import { getGitDiscardRevision } from '@/api';
import { useTranslation } from 'react-i18next';
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from '@/components/ui/context-menu';
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import type { GitFileChangeVm } from '@/types';

export function SourceControlDiscardMenu({ change, disabled, pending, onDiscard, children }: {
  change: GitFileChangeVm;
  disabled: boolean;
  pending: boolean;
  onDiscard: () => void;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  return <ContextMenu>
      <ContextMenuTrigger asChild><div className="min-w-0" aria-busy={pending}>
        {children}
      </div></ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem variant="destructive" disabled={disabled || change.submodule} onSelect={onDiscard}>{t('sourceControl.discardChange')}</ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>;
}

export function DiscardConfirmation({ projectId, workspacePath, change, onCancel, onDiscard }: {
  projectId: string;
  workspacePath?: string | null;
  change: GitFileChangeVm;
  onCancel: () => void;
  onDiscard: (revision: string) => void;
}) {
  const { t } = useTranslation();
  const [revision, setRevision] = useState<string | null>();
  const oldPath = change.kind === 'renamed' ? change.oldPath : null;
  useEffect(() => {
    let live = true;
    setRevision(undefined);
    void getGitDiscardRevision(projectId, workspacePath, change.path, oldPath).then(
      value => { if (live) setRevision(value); },
      () => { if (live) setRevision(null); },
    );
    return () => { live = false; };
  }, [projectId, workspacePath, change.path, oldPath]);
  return <AlertDialog open onOpenChange={open => { if (!open) onCancel(); }}>
      <AlertDialogContent className="sm:max-w-md">
        <AlertDialogHeader>
          <AlertDialogTitle>{t('sourceControl.discardChange')}</AlertDialogTitle>
          <AlertDialogDescription>{revision === null ? t('sourceControl.discardUnavailable') : revision ? t('sourceControl.discardDescription') : t('common.loading')}</AlertDialogDescription>
        </AlertDialogHeader>
        <p className="min-w-0 break-all font-mono text-xs">{change.oldPath ? `${change.oldPath} → ${change.path}` : change.path}</p>
        <AlertDialogFooter>
          <AlertDialogCancel>{t('common.cancel')}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" disabled={!revision} onClick={() => revision && onDiscard(revision)}>{t('sourceControl.discardChange')}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>;
}
