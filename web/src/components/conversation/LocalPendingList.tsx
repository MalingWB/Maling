import { memo, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, Eye, Loader2, MessageSquare, Pencil } from 'lucide-react';
import { recordLocalManualCheck } from '@/api';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';
import { displayAppError } from '@/i18n';
import type { RemoteTaskVm } from '@/types';
import { stopError } from './deliveryRevisionModel';
import { CATEGORIES, type LocalPendingApi, type PendingEntry, type Registration } from './useLocalPending';
import { readFailure, type AccessLost } from './remoteTaskReads';

const MAX_NOTE_BYTES = 4096;
type SubmissionItem = Extract<PendingEntry['item'], { kind: 'submission' }>;
export interface PendingActions {
  openSheet(entry: PendingEntry, stage: 'review' | 'edit'): void;
  toggleManualCheck(entry: PendingEntry): void;
  handled(entry: PendingEntry): void;
  onAccessLost: AccessLost;
}

/** The same controls are shown on a task row, or beside its local record when filtered out. */
export const PendingEntryView = memo(function PendingEntryView({ entry, actions, registration, noteOpen }: {
  entry: PendingEntry; actions: PendingActions; registration: Registration; noteOpen: boolean;
}) {
  const { t } = useTranslation();
  const { category, item } = entry;
  const id = item.remoteTaskId;
  if (item.kind === 'corrupt') return <span className="text-xs text-muted-foreground">{t('remote.pending.corrupt')}</span>;
  const qualifier = item.step === 'upload' && item.field ? ` (${item.field})`
    : item.step === 'create_defect' && item.ordinal !== undefined ? ` #${item.ordinal + 1}` : '';
  const reason = stopError(item.detail);
  const missing = category === 'draft' && item.missingResult;
  // The desktop says whether a submission can still be started. A result it would not take again is
  // only viewed: no edit entry, and its review is not announced as a way to submit.
  const { resubmittable } = item;
  return <>
    <Badge variant={category === 'revise' ? 'destructive' : 'secondary'} className="text-xs font-normal">
      {t(`remote.pending.tab.${category}`)}
    </Badge>
    <span className="text-xs tabular-nums text-muted-foreground">{t('remote.pending.revision', { revision: item.revision })}</span>
    {missing && <span className="text-xs text-muted-foreground">{t('remote.queue.resultMissing')}</span>}
    {item.step && <span className="min-w-0 text-xs text-muted-foreground">{t(`remote.pending.step.${item.step}`)}{qualifier}</span>}
    {reason && <span className="min-w-0 text-xs text-muted-foreground">{displayAppError(t, reason)}</span>}
    <div className="ml-auto flex min-w-0 flex-wrap items-center gap-2">
      {resubmittable && category !== 'verify' && <Button type="button" variant="outline" size="sm" disabled={noteOpen}
        data-testid={`local-pending-edit-${id}`} onClick={() => actions.openSheet(entry, 'edit')}>
        <Pencil />{t('remote.delivery.edit')}
      </Button>}
      {!missing && <Button type="button" variant="outline" size="sm" disabled={noteOpen}
        data-testid={`local-pending-view-${id}`} onClick={() => actions.openSheet(entry, 'review')}>
        <Eye />{resubmittable && category === 'draft' ? t('remote.result.reviewAction') : t('remote.pending.view')}
      </Button>}
      {category !== 'draft' && <Button type="button" variant="ghost" size="sm" disabled={noteOpen}
        data-testid={`local-pending-manual-check-${id}`} aria-expanded={noteOpen} onClick={() => actions.toggleManualCheck(entry)}>
        <Check />{t('remote.pending.manualCheckAction')}
      </Button>}
    </div>
    {noteOpen && <div className="basis-full">
      <ManualCheckNote key={item.revision} entry={entry} item={item} actions={actions} registration={registration} />
    </div>}
  </>;
});

/** No empty panel, and no duplicate of a delivery that already has a board row. */
export function LocalPendingSection({ pending, actions, registration, displayed, runs, onSelectRun, manual }: {
  pending: LocalPendingApi; actions: PendingActions; registration: Registration | null;
  displayed: ReadonlyMap<string, unknown>; runs: ReadonlyMap<string, RemoteTaskVm>;
  onSelectRun: (projectId: string, taskId: string, runId: string) => void;
  manual: PendingEntry | null;
}) {
  const { t } = useTranslation();
  const { pages, byTask } = pending;
  const rest = [...byTask.values()].filter(entry => !displayed.has(entry.item.remoteTaskId))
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
          return <li key={id} data-testid={`local-pending-item-${id}`} className="flex min-w-0 flex-wrap items-center gap-2 py-2">
            <span className="min-w-0 flex-[1_1_12rem] break-words">{run?.title || id}</span>
            <PendingEntryView entry={entry} registration={registration} actions={actions} noteOpen={manual === entry} />
            {run && <Button type="button" variant="ghost" size="sm" data-testid={`local-pending-open-${id}`}
              onClick={() => onSelectRun(run.projectId!, run.localTaskId!, run.runId!)}>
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

function ManualCheckNote({ entry, item, actions, registration }: {
  entry: PendingEntry; item: SubmissionItem; actions: PendingActions; registration: Registration;
}) {
  const { t } = useTranslation();
  const [note, setNote] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const mounted = useRef(true);
  const inFlight = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const id = item.remoteTaskId;
  const trimmed = note.trim();
  const tooLong = new TextEncoder().encode(trimmed).length > MAX_NOTE_BYTES;
  async function submit() {
    if (!trimmed || tooLong || inFlight.current) return;
    inFlight.current = true;
    setSubmitting(true);
    setError(null);
    try {
      const reply = await recordLocalManualCheck({ locator: { ...registration, remoteTaskId: id }, revision: item.revision, note: trimmed });
      if (!mounted.current) return;
      if (reply.remoteTaskId !== id || reply.revision !== item.revision) throw { code: 'delivery.conflict' };
      actions.handled(entry);
    } catch (failure) {
      if (!mounted.current) return;
      readFailure(failure, actions.onAccessLost);
      inFlight.current = false;
      setSubmitting(false);
      setError(failure);
    }
  }
  const testId = (part: string) => `local-pending-manual-${part}-${id}`;
  return <div className="mb-2 ml-4 space-y-2 border-l-2 border-border/60 py-2 pl-4">
    <Label htmlFor={testId('note')}>{t('remote.pending.manualLabel')}</Label>
    <Textarea id={testId('note')} data-testid={testId('note')} value={note} rows={5} disabled={submitting}
      placeholder={t('remote.pending.manualPlaceholder')} className="min-h-24 resize-y [overflow-wrap:anywhere]"
      onChange={event => setNote(event.target.value)} />
    <p className="text-xs text-muted-foreground">{t('remote.pending.manualHint')}</p>
    {tooLong && <p role="alert" data-testid={testId('limit')} className="text-xs text-destructive">{t('remote.pending.manualTooLong')}</p>}
    {error !== null && <p role="alert" data-testid={testId('error')} className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {displayAppError(t, error)}
    </p>}
    <div className="flex flex-wrap items-center gap-2">
      <Button type="button" variant="outline" size="sm" data-testid={testId('cancel')} disabled={submitting}
        onClick={() => actions.toggleManualCheck(entry)}>{t('common.cancel')}</Button>
      <Button type="button" size="sm" data-testid={testId('submit')} disabled={!trimmed || tooLong || submitting} onClick={() => void submit()}>
        {submitting && <Loader2 className="animate-spin" />}
        {submitting ? t('remote.pending.manualRecording') : t('common.confirm')}
      </Button>
    </div>
  </div>;
}
