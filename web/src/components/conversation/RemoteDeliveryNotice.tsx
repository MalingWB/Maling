import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import {
  abandonRemoteTask, continueRemoteTask, getLocalDeliveryState, subscribeRemoteSourceSettingsUpdates, subscribeRemoteTaskUpdates,
} from '@/api';
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter,
  AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger,
} from '@/components/ui/alert-dialog';
import { displayAppError } from '@/i18n';
import { Button } from '@/components/ui/button';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import type { ConversationRunLocatorVm, LocalRunDeliveryVm } from '@/types';
import { RemoteDeliverySheet } from './RemoteDeliverySheet';
import { deliveryNoticeTextKey } from './remoteTaskDraft';
import { canSubmit, stopError } from './deliveryRevisionModel';
import { readFailure, useTaskRead } from './remoteTaskReads';

/** The desktop resolves ownership by local run, including on direct links and after navigation.
 * Keep the conversation mounted while refreshing its delivery, not the other way around. */
export function RemoteDeliveryNotice({ run, children }: { run: ConversationRunLocatorVm; children: ReactNode }) {
  const { projectId, taskId, taskUuid, runId } = run;
  return <div className="flex h-full min-h-0 flex-col" data-testid="remote-delivery-notice">
    <DeliveryLine key={JSON.stringify([projectId, taskId, taskUuid, runId])} run={{ projectId, taskId, taskUuid, runId }} />
    <div className="min-h-0 flex-1">{children}</div>
  </div>;
}

function DeliveryLine({ run }: { run: ConversationRunLocatorVm }) {
  const { t } = useTranslation();
  const { state, load, invalidate } = useTaskRead<LocalRunDeliveryVm | null>();
  const refresh = () => load('delivery', () => getLocalDeliveryState(run), true);
  useEventDrivenRefresh(refresh, [
    notify => subscribeRemoteTaskUpdates((_, historyWorkspaceId) => {
      if (historyWorkspaceId === undefined) notify();
    }),
    notify => subscribeRemoteSourceSettingsUpdates(() => { invalidate(); notify(); }),
  ], { refreshOnMount: true });

  if (state?.status === 'error' || state?.status === 'unavailable') return (
    <div role="alert" className="flex flex-wrap items-center gap-2 px-4 py-1 text-sm text-muted-foreground">
      {t('remote.delivery.reviewFailed')}
      <Button type="button" size="sm" variant="ghost" onClick={() => void refresh()}>{t('common.retry')}</Button>
    </div>
  );
  if (!state?.value) return null;
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = state.value.locator;
  return <DeliveryActions key={JSON.stringify([workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId])}
    run={run} value={state.value} refresh={refresh} retire={invalidate} />;
}

type Intervention = 'continue' | 'abandon';

function DeliveryActions({ run, value, refresh, retire }: {
  run: ConversationRunLocatorVm; value: LocalRunDeliveryVm; refresh: () => Promise<void>; retire: () => void;
}) {
  const { t } = useTranslation();
  const { delivery, locator, paused, canContinue, canAbandon, staleAfterChange } = value;
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState<Intervention | null>(null);
  const [error, setError] = useState<unknown>(null);
  const inFlight = useRef(false);
  const mounted = useRef(true);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  async function intervene(action: Intervention) {
    if (inFlight.current || (action === 'continue' ? !paused || !canContinue : !canAbandon)) return;
    inFlight.current = true;
    setBusy(action);
    setError(null);
    try {
      await (action === 'continue' ? continueRemoteTask(run) : abandonRemoteTask(run));
      if (mounted.current) await refresh();
    } catch (failure) {
      if (!mounted.current) return;
      readFailure(failure, retire);
      setError(failure);
    } finally {
      inFlight.current = false;
      if (mounted.current) setBusy(null);
    }
  }

  if (!delivery && !paused && !canAbandon) return null;
  const reason = stopError(delivery?.submission.detail);
  const review = delivery && !paused && !staleAfterChange && canSubmit(delivery);
  const close = () => { setOpen(false); void refresh(); };
  const terminal = reason?.code === 'delivery.released' || reason?.code === 'delivery.remote_ended';
  return <>
    <div role="status" data-testid="remote-delivery-notice-line"
      className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-border/60 px-4 py-2 text-sm [overflow-wrap:anywhere]">
      {paused && <span>{t('remote.delivery.paused')}</span>}
      {staleAfterChange ? <span className="text-destructive">{t('errors.delivery.stale_after_change')}</span>
        : delivery && !terminal && <span>{t(deliveryNoticeTextKey(delivery))}</span>}
      {reason && !staleAfterChange && <span className="text-xs text-muted-foreground">{displayAppError(t, reason)}</span>}
      {error !== null && <span role="alert" className="text-xs text-destructive">{displayAppError(t, error)}</span>}
      <span className="ml-auto flex flex-wrap items-center gap-2">
        {delivery && !delivery.missingResult && <Button type="button" size="sm" variant={review ? 'default' : 'outline'}
          disabled={!!busy} data-testid={review ? 'remote-notice-review' : 'remote-notice-view'} onClick={() => setOpen(true)}>
          {t('remote.pending.view')}
        </Button>}
        {paused && canContinue && <Button type="button" size="sm" data-testid="remote-notice-continue"
          disabled={!!busy} onClick={() => void intervene('continue')}>
          {busy === 'continue' && <Loader2 className="animate-spin" />}{t('remote.delivery.continue')}
        </Button>}
        {canAbandon && <AlertDialog>
          <AlertDialogTrigger asChild>
            <Button type="button" size="sm" variant="ghost" disabled={!!busy} data-testid="remote-notice-abandon">
              {busy === 'abandon' && <Loader2 className="animate-spin" />}{t('remote.delivery.abandon')}
            </Button>
          </AlertDialogTrigger>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>{t('remote.delivery.abandon')}</AlertDialogTitle>
              <AlertDialogDescription>{t('remote.delivery.abandonHint')}</AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel>{t('common.cancel')}</AlertDialogCancel>
              <AlertDialogAction variant="destructive" data-testid="remote-notice-abandon-confirm" onClick={() => void intervene('abandon')}>
                {t('remote.delivery.abandon')}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>}
      </span>
    </div>
    {open && delivery && !delivery.missingResult && <RemoteDeliverySheet key={delivery.revision} locator={locator}
      revision={delivery.revision} readOnly={!review} staleAfterChange={staleAfterChange}
      onClose={close} onStale={close} onAccessLost={retire} />}
  </>;
}
