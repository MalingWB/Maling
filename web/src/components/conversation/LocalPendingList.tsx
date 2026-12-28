import { memo, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, CircleAlert, Loader2, MessageSquare, Send, TriangleAlert } from 'lucide-react';
import { acknowledgeLocalDelivery } from '@/api';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { displayAppError } from '@/i18n';
import type { RemoteTaskVm } from '@/types';
import { stopError } from './deliveryRevisionModel';
import { CATEGORIES, type LocalPendingApi, type PendingEntry, type Registration } from './useLocalPending';
import { readFailure, type AccessLost } from './remoteTaskReads';

export interface PendingActions {
  handled(entry: PendingEntry): void;
  onAccessLost: AccessLost;
}

const PENDING_TONES = {
  attention: [TriangleAlert, 'bg-gold-warning/15 text-gold-warning'],
  draft: [Send, 'bg-gold-attention/15 text-gold-attention'],
  error: [CircleAlert, 'bg-gold-danger/15 text-gold-danger'],
} as const;

export function PendingBadge({ tone, children }: { tone: keyof typeof PENDING_TONES; children: string }) {
  const [Icon, color] = PENDING_TONES[tone];
  return <Badge variant="ghost" className={`max-w-full gap-1.5 rounded-md px-2 py-1 font-semibold whitespace-normal ${color}`}>
    <Icon aria-hidden="true" strokeWidth={2.5} /><span className="text-foreground">{children}</span>
  </Badge>;
}

/** Only the original conversation can submit a result. */
export const PendingEntryView = memo(function PendingEntryView({ entry, actions, registration }: {
  entry: PendingEntry; actions: PendingActions; registration: Registration;
}) {
  const { t } = useTranslation();
  const { category, item } = entry;
  if (item.kind === 'corrupt') return <PendingBadge tone="error">{t('remote.pending.corrupt')}</PendingBadge>;
  const qualifier = item.step === 'upload' && item.field ? ` (${item.field})`
    : item.step === 'create_defect' && item.ordinal !== undefined ? ` #${item.ordinal + 1}` : '';
  const reason = stopError(item.detail);
  const missing = category === 'draft' && item.missingResult;
  return <>
    <PendingBadge tone={item.state === 'failed' ? 'error' : category}>{t(`remote.pending.tab.${category}`)}</PendingBadge>
    <span className="text-xs tabular-nums text-muted-foreground">{t('remote.pending.revision', { revision: item.revision })}</span>
    {missing && <span className="text-xs text-muted-foreground">{t('remote.queue.resultMissing')}</span>}
    {item.staleAfterChange && <span className="text-xs text-muted-foreground">{t('errors.delivery.stale_after_change')}</span>}
    {item.step && <span className="min-w-0 text-xs text-muted-foreground">{t(`remote.pending.step.${item.step}`)}{qualifier}</span>}
    {reason && !item.staleAfterChange && <span className="min-w-0 text-xs text-muted-foreground">{displayAppError(t, reason)}</span>}
    {category === 'attention' && item.canAcknowledge === true && <Acknowledge key={JSON.stringify([registration.registrationId, item.remoteTaskId, item.revision])}
      entry={entry} registration={registration} actions={actions} />}
  </>;
});

/** No empty panel, and no duplicate of a delivery that already has a board row. */
export function LocalPendingSection({ pending, actions, registration, displayed, runs, onSelectRun, showUnmatched = true }: {
  pending: LocalPendingApi; actions: PendingActions; registration: Registration | null;
  displayed: ReadonlyMap<string, unknown>; runs: ReadonlyMap<string, RemoteTaskVm>;
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
  showUnmatched?: boolean;
}) {
  const { t } = useTranslation();
  const { pages, byTask } = pending;
  const rest = [...byTask.values()].filter(entry => showUnmatched && !displayed.has(entry.item.remoteTaskId))
    .sort((a, b) => b.item.updatedAt - a.item.updatedAt);
  const failed = CATEGORIES.filter(name => pages[name].view?.failure);
  const more = CATEGORIES.filter(name => pages[name].view?.chunks.at(-1)?.nextCursor);
  const clipped = CATEGORIES.filter(name => pages[name].view?.clipped);
  const loading = CATEGORIES.some(name => {
    const view = pages[name].view;
    return !view || !!(view.reading && !view.chunks.length);
  });
  if (!rest.length && !failed.length && !more.length && !clipped.length && !loading) return null;
  return <section data-testid="local-pending" className="min-w-0 border-b border-border/60 py-2">
    {rest.length > 0 && registration && <>
      <h2 className="text-xs font-medium text-muted-foreground">{t('remote.board.local')}</h2>
      <ul className="divide-y divide-border/60">
        {rest.map(entry => {
          const id = entry.item.remoteTaskId;
          const run = runs.get(id);
          const item = entry.item;
          const target = item.kind === 'submission' && item.projectId && item.taskId && item.runId
            ? { projectId: item.projectId, localTaskId: item.taskId, runId: item.runId } : run;
          return <li key={id} data-testid={`local-pending-item-${id}`} className="flex min-w-0 flex-wrap items-center gap-2 py-2">
            <span className="min-w-0 flex-[1_1_12rem] break-words">{run?.title || id}</span>
            <PendingEntryView entry={entry} registration={registration} actions={actions} />
            {target?.projectId && target.localTaskId && target.runId && <Button type="button" variant="ghost" size="sm" data-testid={`local-pending-open-${id}`}
              onClick={() => onSelectRun(target.projectId!, target.localTaskId!, target.runId!)}>
              <MessageSquare />{t('remote.board.openRun')}
            </Button>}
          </li>;
        })}
      </ul>
    </>}
    {loading && <p role="status" className="flex items-center gap-2 text-xs text-muted-foreground">
      <Loader2 className="size-4 animate-spin" />{t('remote.pending.loading')}
    </p>}
    {failed.map((name, index) => {
      const { view, read } = pages[name];
      const failure = view!.failure!;
      const unavailable = failure.status === 'unavailable';
      const testId = failure.operation === 'refresh' ? 'local-pending-refresh-retry' : 'local-pending-retry';
      return <div key={name} className="flex flex-wrap items-center justify-center gap-2 py-2 text-sm">
        <p role="alert" className={unavailable ? 'text-muted-foreground' : 'text-destructive'}>
          {t(`remote.pending.tab.${name}`)} · {t(unavailable ? 'remote.pending.unavailable' : 'remote.pending.loadFailed')}
        </p>
        <Button size="sm" variant="outline" data-testid={index ? `${testId}-${name}` : testId}
          onClick={() => void read(failure.operation)}>{t('common.retry')}</Button>
      </div>;
    })}
    {(more.length > 0 || clipped.length > 0) && <div className="flex justify-center gap-2 pt-2">
      {clipped.length > 0 && <Button type="button" size="sm" variant="ghost" disabled={clipped.some(name => !!pages[name].view?.reading)}
        onClick={() => clipped.forEach(name => void pages[name].read('first'))}>{t('common.back')}</Button>}
      {more.length > 0 && <Button type="button" variant="outline" size="sm" data-testid="local-pending-more"
        disabled={more.some(name => !!pages[name].view?.reading || !!pages[name].view?.failure)}
        onClick={() => more.forEach(name => void pages[name].read('more'))}>
        {more.some(name => pages[name].view?.reading === 'more') ? <Loader2 className="animate-spin" /> : <ChevronDown />}
        {t('remote.pending.more')}
      </Button>}
    </div>}
  </section>;
}

function Acknowledge({ entry, actions, registration }: {
  entry: PendingEntry; actions: PendingActions; registration: Registration;
}) {
  const { t } = useTranslation();
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const mounted = useRef(true);
  const inFlight = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const id = entry.item.remoteTaskId;
  async function submit() {
    if (entry.item.kind !== 'submission' || inFlight.current) return;
    inFlight.current = true;
    setSubmitting(true);
    setError(null);
    try {
      await acknowledgeLocalDelivery({ locator: { ...registration, remoteTaskId: id }, revision: entry.item.revision });
      if (mounted.current) actions.handled(entry);
    } catch (failure) {
      if (!mounted.current) return;
      readFailure(failure, actions.onAccessLost);
      setError(failure);
    } finally {
      inFlight.current = false;
      if (mounted.current) setSubmitting(false);
    }
  }
  return <>
    <Button type="button" variant="outline" size="sm" data-testid={`local-pending-acknowledge-${id}`}
      disabled={submitting} onClick={() => void submit()}>
      {submitting && <Loader2 className="animate-spin" />}{t('remote.pending.acknowledge')}
    </Button>
    {error !== null && <span role="alert" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {displayAppError(t, error)}
    </span>}
  </>;
}
