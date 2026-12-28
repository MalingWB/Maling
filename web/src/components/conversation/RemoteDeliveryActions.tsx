import { useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { abandonRemoteTask, getConversationTaskSummary, getLocalDeliveryState } from '@/api';
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter,
  AlertDialogHeader, AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import { displayAppError } from '@/i18n';
import type { RemoteBoardTaskVm, RemoteQueueLocator, RemoteTaskVm } from '@/types';
import type { PendingActions } from './LocalPendingList';
import { RemoteDeliverySheet } from './RemoteDeliverySheet';
import { checkBoardScope, readFailure } from './remoteTaskReads';
import type { PendingEntry, Registration } from './useLocalPending';

type Run = [projectId: string, taskId: string, runId: string, taskUuid?: string];

export function rowRun(localRun?: RemoteBoardTaskVm['localRun'], pending?: PendingEntry, local?: RemoteTaskVm): Run | null {
  if (localRun) return [localRun.projectId, localRun.taskId, localRun.runId, localRun.taskUuid];
  const item = pending?.item;
  if (item?.kind === 'submission' && item.projectId && item.taskId && item.runId) return [item.projectId, item.taskId, item.runId];
  return local?.projectId && local.localTaskId && local.runId ? [local.projectId, local.localTaskId, local.runId] : null;
}

const conflict = { code: 'delivery.conflict', params: {} };

/** Only the selected row needs a managed-run lookup. The short live and pending links lack the task UUID. */
async function resolveRun([projectId, taskId, runId, taskUuid]: Run, locator: RemoteQueueLocator) {
  if (!taskUuid) {
    const task = await getConversationTaskSummary(projectId, taskId);
    if (task.projectId !== projectId || task.taskId !== taskId || !task.taskUuid) throw conflict;
    taskUuid = task.taskUuid;
  }
  const run = { projectId, taskId, runId, taskUuid };
  const state = await getLocalDeliveryState(run);
  if (!state) throw conflict;
  checkBoardScope(locator, state.locator);
  if (state.locator.runtimeId !== locator.runtimeId || state.locator.registrationId !== locator.registrationId
    || state.locator.remoteTaskId !== locator.remoteTaskId) throw conflict;
  return { run, state };
}

interface RowProps {
  registration: Registration;
  remoteTaskId: string;
  run: Run | null;
  active: boolean;
  pending?: PendingEntry;
  localDeliveryRevision?: number;
  actions: PendingActions;
}

export function RemoteDeliveryActions(props: RowProps) {
  const { registration, remoteTaskId, run, active, pending } = props;
  const item = pending?.item;
  if (item?.kind === 'corrupt') return null;
  const revision = item?.missingResult ? undefined : item?.revision ?? props.localDeliveryRevision;
  const abandon = !!run && (item ? !item.canAcknowledge : active);
  if (!revision && !abandon) return null;
  const key = JSON.stringify([registration.workspaceId, registration.bindingGeneration, registration.runtimeId,
    registration.registrationId, remoteTaskId, run, item?.revision, revision, abandon]);
  return <ActionButtons key={key} {...props} revision={revision} abandon={abandon} />;
}

function ActionButtons({ registration, remoteTaskId, run, pending, actions, revision, abandon }: RowProps & { revision?: number; abandon: boolean }) {
  const { t } = useTranslation();
  const [action, setAction] = useState<'view' | 'confirm' | 'abandon' | null>(null);
  const [error, setError] = useState<unknown>(null);
  const writing = useRef(false);
  const mounted = useRef(true);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const locator = { ...registration, remoteTaskId };
  const item = pending?.item.kind === 'submission' ? pending.item : undefined;
  const review = item?.state === 'none' && item.resubmittable && !item.staleAfterChange;
  async function confirm() {
    if (!run || writing.current || !abandon) return;
    writing.current = true;
    setAction('abandon');
    setError(null);
    try {
      const current = await resolveRun(run, locator);
      if (!mounted.current) return;
      if (!current.state.canAbandon || (item && current.state.delivery && current.state.delivery.revision !== item.revision)) throw conflict;
      await abandonRemoteTask(current.run);
      if (mounted.current && pending) actions.handled(pending);
    } catch (failure) {
      if (!mounted.current) return;
      readFailure(failure, actions.onAccessLost);
      setError(failure);
    } finally {
      writing.current = false;
      if (mounted.current) setAction(null);
    }
  }
  return <>
    {error !== null && <span role="alert" className="min-w-0 text-xs text-destructive">{displayAppError(t, error)}</span>}
    {revision !== undefined && <Button type="button" size="sm" variant={review ? 'default' : 'outline'} aria-haspopup="dialog"
      data-testid={`local-pending-view-${remoteTaskId}`} disabled={!!action} onClick={() => setAction('view')}>
      {t('remote.pending.view')}
    </Button>}
    {abandon && <Button type="button" size="sm" variant="ghost" aria-haspopup="dialog" disabled={!!action}
      data-testid={`remote-abandon-${remoteTaskId}`} onClick={() => setAction('confirm')}>
      {action === 'abandon' && <Loader2 className="animate-spin" />}{t('remote.delivery.abandon')}
    </Button>}
    {action === 'confirm' && abandon && <AlertDialog open onOpenChange={open => { if (!open && !writing.current) setAction(null); }}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t('remote.delivery.abandon')}</AlertDialogTitle>
          <AlertDialogDescription>{t('remote.delivery.abandonHint')}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t('common.cancel')}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" data-testid="remote-abandon-confirm" onClick={() => void confirm()}>
            {t('remote.delivery.abandon')}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>}
    {action === 'view' && revision !== undefined && <RemoteDeliverySheet locator={locator} revision={revision}
      readOnly={!!item && !review} staleAfterChange={item?.staleAfterChange} onAccessLost={actions.onAccessLost}
      onAccepted={() => pending && actions.handled(pending)} onClose={() => setAction(null)}
      onStale={() => { setAction(null); setError(conflict); }} />}
  </>;
}
