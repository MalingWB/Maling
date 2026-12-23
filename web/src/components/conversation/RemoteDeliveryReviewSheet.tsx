import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import {
  confirmLocalDeliveryDefects, reviewLocalDeliveryDefects, revokeLocalDeliveryDefects, submitLocalDelivery,
} from '@/api';
import { displayAppError } from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import type {
  LocalDeliveryReviewVm, RemoteDeliveryOutcomeVm, RemoteQueueLocator, SubmitLocalDeliveryRequest,
} from '@/types';
import { readFailure, type AccessLost } from './remoteTaskReads';

export interface RemoteDeliveryReviewSheetProps {
  locator: RemoteQueueLocator;
  revision: number;
  onClose: () => void;
  onStale?: () => void;
  onSubmitted: (delivery: RemoteDeliveryOutcomeVm) => void;
  onAccessLost?: AccessLost;
}

type ReviewState =
  | { status: 'loading' }
  | { status: 'ready'; value: LocalDeliveryReviewVm }
  | { status: 'failed'; error: unknown };

type ReviewAction = 'confirm' | 'revoke' | 'submit';

const MAX_REFERENCES = 50;

function errorCode(error: unknown): string | null {
  return error && typeof error === 'object' && 'code' in error && typeof error.code === 'string'
    ? error.code : null;
}

function requiresRefresh(error: unknown) {
  const code = errorCode(error);
  return code === 'delivery.conflict' || code === 'delivery.confirmation_required';
}

export function RemoteDeliveryReviewSheet(props: RemoteDeliveryReviewSheetProps) {
  const { locator, revision, onClose, onStale, onSubmitted, onAccessLost } = props;
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = locator;
  const { t } = useTranslation();
  const [state, setState] = useState<ReviewState>({ status: 'loading' });
  const [action, setAction] = useState<ReviewAction | null>(null);
  const [actionError, setActionError] = useState<unknown>(null);
  const sequenceRef = useRef(0);
  const mountedRef = useRef(true);
  const onAccessLostRef = useRef(onAccessLost);
  const onStaleRef = useRef(onStale);
  useLayoutEffect(() => {
    onAccessLostRef.current = onAccessLost;
    onStaleRef.current = onStale;
  });
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      sequenceRef.current += 1;
    };
  }, []);

  const load = useCallback(() => {
    const current = ++sequenceRef.current;
    setState({ status: 'loading' });
    setActionError(null);
    void (async () => {
      try {
        const value = await reviewLocalDeliveryDefects({
          locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
          revision,
        });
        if (!mountedRef.current || current !== sequenceRef.current) return;
        setState({ status: 'ready', value });
      } catch (error) {
        if (!mountedRef.current || current !== sequenceRef.current) return;
        readFailure(error, onAccessLostRef.current);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        if (requiresRefresh(error) && onStaleRef.current) {
          onStaleRef.current();
          return;
        }
        setState({ status: 'failed', error });
      }
    })();
  }, [workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId, revision]);

  useEffect(() => { load(); }, [load]);

  const busy = action !== null;
  const review = state.status === 'ready' ? state.value : null;
  const confirmRequired = !!review && review.defects.length > 0 && (!review.confirmed || !review.handle);

  async function toggleConfirmation() {
    if (!review || busy) return;
    const target = review;
    const nextAction: ReviewAction = target.confirmed ? 'revoke' : 'confirm';
    setAction(nextAction);
    setActionError(null);
    try {
      const ticket = target.confirmed
        ? await revokeLocalDeliveryDefects({ handle: target.handle })
        : await confirmLocalDeliveryDefects({ handle: target.handle });
      if (!mountedRef.current) return;
      setAction(null);
      setState((previous): ReviewState => previous.status === 'ready' && previous.value.handle === target.handle
        ? {
          status: 'ready',
          value: {
            ...previous.value,
            confirmed: ticket.confirmed,
            revision: ticket.revision,
            editGeneration: ticket.editGeneration,
          },
        }
        : previous);
    } catch (error) {
      if (!mountedRef.current) return;
      setAction(null);
      readFailure(error, onAccessLostRef.current);
      if (!mountedRef.current) return;
      if (requiresRefresh(error)) {
        load();
        return;
      }
      setActionError(error);
    }
  }

  async function submit() {
    if (!review || busy || (review.defects.length > 0 && (!review.confirmed || !review.handle))) return;
    const target = review;
    setAction('submit');
    setActionError(null);
    try {
      const request: SubmitLocalDeliveryRequest = {
        locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
        revision: target.revision,
        editGeneration: target.editGeneration,
        ...(target.defects.length > 0 && target.handle ? { confirmationHandle: target.handle } : {}),
      };
      const result = await submitLocalDelivery(request);
      if (!mountedRef.current) return;
      setAction(null);
      onSubmitted(result.delivery);
      onClose();
    } catch (error) {
      if (!mountedRef.current) return;
      setAction(null);
      readFailure(error, onAccessLostRef.current);
      if (!mountedRef.current) return;
      if (requiresRefresh(error)) {
        load();
        return;
      }
      setActionError(error);
    }
  }

  const confirmLabel = action === 'confirm' ? t('remote.delivery.confirming')
    : action === 'revoke' ? t('remote.delivery.revoking')
    : review?.confirmed ? t('remote.delivery.revokeDefects') : t('remote.delivery.confirmDefects');
  const submitLabel = action === 'submit' ? t('remote.delivery.submitting') : t('remote.delivery.submit');

  return (
    <Sheet open onOpenChange={open => { if (!open && !busy) onClose(); }}>
      <SheetContent
        data-testid="delivery-review-sheet"
        aria-describedby={undefined}
        closeLabel={t('common.close')}
        resizeStorageKey="remote-delivery-review"
        minSize={320}
        defaultSize={520}
        maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
      >
        <SheetHeader className="shrink-0 pr-12">
          <SheetTitle className="[overflow-wrap:anywhere]">{t('remote.delivery.reviewTitle')}</SheetTitle>
        </SheetHeader>
        <div className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
          {state.status === 'loading' && (
            <p role="status" className="flex items-center gap-2 text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />{t('remote.delivery.loading')}
            </p>
          )}
          {state.status === 'failed' && <ReviewFailure error={state.error} retry={load} />}
          {review && <ReviewView review={review} />}
        </div>
        {review && (
          <div className="shrink-0 space-y-2 border-t border-border/60 px-4 py-3">
            {actionError !== null && (
              <p role="alert" data-testid="delivery-review-error" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
                {displayAppError(t, actionError)}
              </p>
            )}
            {confirmRequired && (
              <p id="delivery-review-confirm-required" className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">
                {t('remote.delivery.confirmRequired')}
              </p>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2">
              {review.defects.length > 0 && (
                <Button type="button" variant="outline" data-testid="delivery-review-confirm"
                  disabled={busy} onClick={() => void toggleConfirmation()}>
                  {(action === 'confirm' || action === 'revoke') && <Loader2 className="animate-spin" />}
                  {confirmLabel}
                </Button>
              )}
              <Button type="button" data-testid="delivery-review-submit"
                disabled={busy || confirmRequired}
                aria-describedby={confirmRequired ? 'delivery-review-confirm-required' : undefined}
                onClick={() => void submit()}>
                {action === 'submit' && <Loader2 className="animate-spin" />}
                {submitLabel}
              </Button>
            </div>
          </div>
        )}
      </SheetContent>
    </Sheet>
  );
}

function ReviewFailure({ error, retry }: { error: unknown; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center gap-2">
    <p role="alert" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {t('remote.delivery.reviewFailed')} {displayAppError(t, error)}
    </p>
    <Button type="button" variant="outline" size="sm" data-testid="delivery-review-retry" onClick={retry}>
      {t('common.retry')}
    </Button>
  </div>;
}

function ReviewView({ review }: { review: LocalDeliveryReviewVm }) {
  const { t } = useTranslation();
  const hasReasonBlock = Boolean(review.reason) || review.blockCategory !== undefined || Boolean(review.blockIssueId);
  const conclusionVariant = review.conclusion === 'pass' ? 'default'
    : review.conclusion === 'fail' ? 'destructive' : 'secondary';
  return <div className="space-y-5">
    <dl className="space-y-3">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <dt className="text-xs font-medium text-muted-foreground">{t('remote.pending.conclusionLabel')}</dt>
        <dd>
          <Badge variant={conclusionVariant} className="text-xs font-normal">
            {t(`remote.pending.conclusion.${review.conclusion}`)}
          </Badge>
        </dd>
      </div>
      {hasReasonBlock && (
        <div>
          <dt className="mb-1 text-xs font-medium text-muted-foreground">{t('remote.pending.reasonLabel')}</dt>
          <dd className="space-y-1">
            {review.reason && <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{review.reason}</p>}
            {(review.blockCategory !== undefined || review.blockIssueId) && (
              <p className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs">
                {review.blockCategory !== undefined && (
                  <Badge variant="outline" className="text-xs font-normal">
                    {t(`remote.pending.blockCategory.${review.blockCategory}`)}
                  </Badge>
                )}
                {review.blockIssueId && (
                  <span className="min-w-0 whitespace-pre-wrap break-all text-muted-foreground [overflow-wrap:anywhere]">
                    {review.blockIssueId}
                  </span>
                )}
              </p>
            )}
          </dd>
        </div>
      )}
      {review.note && (
        <div>
          <dt className="mb-1 text-xs font-medium text-muted-foreground">{t('remote.pending.noteLabel')}</dt>
          <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]">{review.note}</dd>
        </div>
      )}
    </dl>

    {review.fields.length > 0 && <ReviewFields fields={review.fields} />}
    {review.attachments.length > 0 && <ReviewAttachments attachments={review.attachments} />}
    {review.defects.length > 0 && <ReviewDefects defects={review.defects} />}
    <ReviewReferences bugIds={review.bugIds} bugIdCount={review.bugIdCount} />
  </div>;
}

function ReviewFields({ fields }: { fields: LocalDeliveryReviewVm['fields'] }) {
  const { t } = useTranslation();
  return <section className="space-y-2">
    <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.fieldsLabel')}</h3>
    <dl className="space-y-2">
      {fields.map((field, index) => (
        <div key={`${field.key}\u0000${index}`} className="min-w-0">
          <dt className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
            <span className="break-words font-medium">{field.key}</span>
            <span className="text-xs text-muted-foreground">{t(`remote.pending.fieldKind.${field.kind}`)}</span>
          </dt>
          <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]">{field.value}</dd>
        </div>
      ))}
    </dl>
  </section>;
}

function ReviewAttachments({ attachments }: { attachments: LocalDeliveryReviewVm['attachments'] }) {
  const { t } = useTranslation();
  return <section className="space-y-2">
    <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.attachmentsLabel')}</h3>
    <ul className="space-y-1">
      {attachments.map((attachment, index) => (
        <li key={`${attachment.field}\u0000${attachment.name}\u0000${index}`}
          className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
          <span className="min-w-0 break-words text-xs text-muted-foreground">{attachment.field}</span>
          <span className="min-w-0 break-words">{attachment.name}</span>
          <span className="shrink-0 text-xs tabular-nums text-muted-foreground">{formatSize(attachment.bytes)}</span>
        </li>
      ))}
    </ul>
  </section>;
}

function ReviewDefects({ defects }: { defects: LocalDeliveryReviewVm['defects'] }) {
  const { t } = useTranslation();
  return <section className="space-y-2">
    <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.defectsLabel')}</h3>
    <ul className="space-y-2">
      {defects.map((defect, index) => (
        <li key={`${defect.ordinal}\u0000${index}`} className="min-w-0 space-y-0.5">
          <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
            <span className="shrink-0 text-xs tabular-nums text-muted-foreground">#{defect.ordinal + 1}</span>
            <span className="min-w-0 break-words">{defect.title}</span>
          </p>
          <p className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
            <span>{t(`remote.pending.defectSeverity.${defect.severity}`)}</span>
            <span>{t(`remote.pending.foundStage.${defect.foundStage}`)}</span>
          </p>
        </li>
      ))}
    </ul>
  </section>;
}

function ReviewReferences({ bugIds, bugIdCount }: { bugIds: string[]; bugIdCount: number }) {
  const { t } = useTranslation();
  const shown = bugIds.slice(0, MAX_REFERENCES);
  return <section className="space-y-2">
    <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.referencesLabel')}</h3>
    {shown.length > 0 ? (
      <ul className="space-y-1">
        {shown.map((bugId, index) => (
          <li key={`${bugId}\u0000${index}`} className="break-all font-mono text-xs">{bugId}</li>
        ))}
      </ul>
    ) : (
      <p className="text-xs text-muted-foreground">{t('remote.delivery.noReferences')}</p>
    )}
    {bugIdCount > shown.length && (
      <p className="text-xs text-muted-foreground">
        {t('remote.pending.referencesMore', { count: bugIdCount, shown: shown.length })}
      </p>
    )}
  </section>;
}
