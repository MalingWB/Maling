import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { reviewLocalDeliveryRevision, saveLocalDeliveryRevision } from '@/api';
import { displayAppError } from '@/i18n';
import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import type {
  LocalDeliveryRevisionRequest, LocalDeliveryRevisionVm, RemoteDeliveryOutcomeVm,
  RemoteQueueLocator, SaveLocalDeliveryRevisionRequest,
} from '@/types';
import { DeliveryRevisionForm } from './DeliveryRevisionForm';
import {
  MAX_DEFECTS, buildRevisionChanges, createFormState, errorCode, evaluateRevision,
  type AppendedDraft, type RemainingDraft, type RevisionFormState,
} from './deliveryRevisionModel';
import { readFailure, type AccessLost } from './remoteTaskReads';

export interface RemoteDeliveryRevisionSheetProps {
  locator: RemoteQueueLocator;
  revision: number;
  operationId: string;
  onClose: () => void;
  onStale?: () => void;
  onSaved: (delivery: RemoteDeliveryOutcomeVm) => void;
  onAccessLost?: AccessLost;
}

type RevisionState =
  | { status: 'loading' }
  | { status: 'ready'; value: LocalDeliveryRevisionVm }
  | { status: 'failed'; error: unknown };

export function RemoteDeliveryRevisionSheet(props: RemoteDeliveryRevisionSheetProps) {
  const { locator, revision, operationId, onClose, onStale, onSaved, onAccessLost } = props;
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = locator;
  const { t } = useTranslation();
  const [state, setState] = useState<RevisionState>({ status: 'loading' });
  const [form, setForm] = useState<RevisionFormState | null>(null);
  const [saving, setSaving] = useState(false);
  const [actionError, setActionError] = useState<unknown>(null);
  const sequenceRef = useRef(0);
  const mountedRef = useRef(true);
  const savingRef = useRef(false);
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
    setForm(null);
    setActionError(null);
    void (async () => {
      try {
        const request: LocalDeliveryRevisionRequest = {
          locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
          revision,
          operationId,
        };
        const value = await reviewLocalDeliveryRevision(request);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        setState({ status: 'ready', value });
        setForm(createFormState(value));
      } catch (error) {
        if (!mountedRef.current || current !== sequenceRef.current) return;
        readFailure(error, onAccessLostRef.current);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        if (errorCode(error) === 'delivery.conflict' && onStaleRef.current) {
          onStaleRef.current();
          return;
        }
        setState({ status: 'failed', error });
      }
    })();
  }, [workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId, revision, operationId]);

  useEffect(() => { load(); }, [load]);

  const review = state.status === 'ready' ? state.value : null;
  const evaluation = review && form ? evaluateRevision(review, form) : null;
  const busy = saving;

  function updateForm(patch: Partial<RevisionFormState>) {
    setForm(previous => previous ? { ...previous, ...patch } : previous);
  }

  function updateField(key: string, value: string) {
    setForm(previous => previous
      ? { ...previous, fieldValues: new Map(previous.fieldValues).set(key, value) }
      : previous);
  }

  function updateRemaining(ordinal: number, patch: Partial<RemainingDraft>) {
    setForm(previous => previous ? {
      ...previous,
      remaining: previous.remaining.map(defect => defect.ordinal === ordinal ? { ...defect, ...patch } : defect),
    } : previous);
  }

  function updateAppended(index: number, patch: Partial<AppendedDraft>) {
    setForm(previous => previous ? {
      ...previous,
      appended: previous.appended.map((defect, current) => current === index ? { ...defect, ...patch } : defect),
    } : previous);
  }

  function addDefect() {
    setForm(previous => {
      if (!previous) return previous;
      const activeCount = (review?.lockedBugIds.length ?? 0)
        + previous.remaining.filter(defect => !defect.removed).length + previous.appended.length;
      if (activeCount >= MAX_DEFECTS) return previous;
      return { ...previous, appended: [...previous.appended, { title: '', severity: 'major', foundStage: 'test' }] };
    });
  }

  async function save() {
    if (!review || !form || !evaluation || savingRef.current || !evaluation.valid) return;
    const target = review;
    const { changes } = buildRevisionChanges(target, form);
    savingRef.current = true;
    setSaving(true);
    setActionError(null);
    try {
      const request: SaveLocalDeliveryRevisionRequest = {
        locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
        handle: target.handle,
        changes,
      };
      const result = await saveLocalDeliveryRevision(request);
      savingRef.current = false;
      if (!mountedRef.current) return;
      setSaving(false);
      onSaved(result.delivery);
      onClose();
    } catch (error) {
      savingRef.current = false;
      if (!mountedRef.current) return;
      setSaving(false);
      readFailure(error, onAccessLostRef.current);
      if (!mountedRef.current) return;
      if (errorCode(error) === 'delivery.conflict') {
        load();
        return;
      }
      setActionError(error);
    }
  }

  return (
    <Sheet open onOpenChange={open => { if (!open && !busy) onClose(); }}>
      <SheetContent
        data-testid="delivery-revision-sheet"
        aria-describedby={undefined}
        closeLabel={t('common.close')}
        resizeStorageKey="remote-delivery-revision"
        minSize={320}
        defaultSize={520}
        maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
      >
        <SheetHeader className="shrink-0 pr-12">
          <SheetTitle className="[overflow-wrap:anywhere]">{t('remote.revision.reviewTitle')}</SheetTitle>
        </SheetHeader>
        <div className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
          {state.status === 'loading' && (
            <p role="status" className="flex items-center gap-2 text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />{t('remote.revision.loading')}
            </p>
          )}
          {state.status === 'failed' && <RevisionFailure error={state.error} retry={load} />}
          {review && form && evaluation && (
            <DeliveryRevisionForm
              testIdPrefix="delivery-revision"
              messageNamespace="remote.revision"
              review={review}
              form={form}
              busy={busy}
              onUpdateForm={updateForm}
              onFieldChange={updateField}
              onUpdateRemaining={updateRemaining}
              onUpdateAppended={updateAppended}
              onAddDefect={addDefect}
              onClearError={() => setActionError(null)}
            />
          )}
        </div>
        {review && form && evaluation && (
          <div className="shrink-0 space-y-2 border-t border-border/60 px-4 py-3">
            {actionError !== null && (
              <p role="alert" data-testid="delivery-revision-error" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
                {displayAppError(t, actionError)}
              </p>
            )}
            {evaluation.hasFormatIssue && (
              <p role="alert" data-testid="delivery-revision-validation" className="min-w-0 text-xs text-destructive [overflow-wrap:anywhere]">
                {t('remote.revision.invalidFormat')}
              </p>
            )}
            {evaluation.formatValid && !evaluation.changed && (
              <p data-testid="delivery-revision-no-changes" className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">
                {t('remote.revision.noChanges')}
              </p>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button
                type="button"
                data-testid="delivery-revision-save"
                disabled={!evaluation.valid || saving}
                onClick={() => void save()}
              >
                {saving && <Loader2 className="animate-spin" />}
                {saving ? t('remote.revision.saving') : t('remote.revision.save')}
              </Button>
            </div>
          </div>
        )}
      </SheetContent>
    </Sheet>
  );
}

function RevisionFailure({ error, retry }: { error: unknown; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center gap-2">
    <p role="alert" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {t('remote.revision.reviewFailed')} {displayAppError(t, error)}
    </p>
    <Button type="button" variant="outline" size="sm" data-testid="delivery-revision-retry" onClick={retry}>
      {t('common.retry')}
    </Button>
  </div>;
}
