import { useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { getLocalDeliveryState, subscribeRemoteSourceSettingsUpdates, subscribeRemoteTaskUpdates } from '@/api';
import { displayAppError } from '@/i18n';
import { Button } from '@/components/ui/button';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import type { ConversationRunLocatorVm, LocalRunDeliveryVm } from '@/types';
import { RemoteDeliverySheet } from './RemoteDeliverySheet';
import { deliveryNoticeActions, deliveryNoticeTextKey, type DeliveryNoticeAction } from './remoteTaskDraft';
import { stopError } from './deliveryRevisionModel';
import { useTaskRead } from './remoteTaskReads';

/** How an entry opens the sheet and how it reads. Only a review that can lead to a submission says so. */
const ENTRIES: Record<DeliveryNoticeAction, { stage: 'edit' | 'review'; label: string; variant: 'outline' | 'default' }> = {
  edit: { stage: 'edit', label: 'remote.delivery.edit', variant: 'outline' },
  review: { stage: 'review', label: 'remote.result.reviewAction', variant: 'default' },
  view: { stage: 'review', label: 'remote.pending.view', variant: 'outline' },
};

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
    value={state.value} refresh={refresh} retire={invalidate} />;
}

/** A different registration retires the sheet. A normal refresh must not reset an edit. */
function DeliveryActions({ value: { delivery, locator }, refresh, retire }: {
  value: LocalRunDeliveryVm; refresh: () => Promise<void>; retire: () => void;
}) {
  const { t } = useTranslation();
  const [sheet, setSheet] = useState<{ stage: 'edit' | 'review'; revision: number } | null>(null);
  const close = () => { setSheet(null); void refresh(); };
  const actions = deliveryNoticeActions(delivery);
  const reason = stopError(delivery.submission.detail);
  return <>
    {actions.length > 0 && <div role="status" data-testid="remote-delivery-notice-line"
      className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-border/60 px-4 py-2 text-sm [overflow-wrap:anywhere]">
      <span>{t(deliveryNoticeTextKey(delivery))}</span>
      {reason && <span className="text-xs text-muted-foreground">{displayAppError(t, reason)}</span>}
      <span className="ml-auto flex items-center gap-2">
        {actions.map(action => <Button type="button" key={action} size="sm" variant={ENTRIES[action].variant}
          data-testid={`remote-notice-${action}`} onClick={() => setSheet({ revision: delivery.revision, stage: ENTRIES[action].stage })}>
          {t(ENTRIES[action].label)}
        </Button>)}
      </span>
    </div>}
    {sheet && <RemoteDeliverySheet locator={locator} revision={sheet.revision} stage={sheet.stage}
      onClose={close} onStale={close} onAccessLost={retire} />}
  </>;
}
