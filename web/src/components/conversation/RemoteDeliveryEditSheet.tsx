import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { reviewLocalDeliveryEdit, saveLocalDeliveryEdit } from '@/api';
import { displayAppError } from '@/i18n';
import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import type {
  LocalDeliveryEditResultVm, LocalDeliveryEditReviewRequest,
  LocalDeliveryEditReviewVm, RemoteDeliveryOutcomeVm, RemoteQueueLocator, SaveLocalDeliveryEditRequest,
} from '@/types';
import { DeliveryRevisionForm } from './DeliveryRevisionForm';
import {
  MAX_DEFECTS, buildRevisionChanges, createFormState, errorCode, evaluateRevision,
  type AppendedDraft, type RemainingDraft, type RevisionFormState,
} from './deliveryRevisionModel';
import { readFailure, type AccessLost } from './remoteTaskReads';

export interface RemoteDeliveryEditSheetProps {
  locator: RemoteQueueLocator;
  revision: number;
  editGeneration: number;
  onClose: () => void;
  onStale?: () => void;
  onSaved: (delivery: RemoteDeliveryOutcomeVm) => void;
  onAccessLost?: AccessLost;
}

type EditState =
  | { status: 'loading' }
  | { status: 'ready'; value: LocalDeliveryEditReviewVm }
  | { status: 'failed'; error: unknown };

export function RemoteDeliveryEditSheet(props: RemoteDeliveryEditSheetProps) {
  const { locator, revision, editGeneration, onClose, onStale, onSaved, onAccessLost } = props;
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = locator;
  const { t } = useTranslation();
  const [state, setState] = useState<EditState>({ status: 'loading' });
  const [form, setForm] = useState<RevisionFormState | null>(null);
  const [saving, setSaving] = useState(false);
  const [actionError, setActionError] = useState<unknown>(null);
  const sequenceRef = useRef(0);
  const mountedRef = useRef(true);
  const actionRef = useRef(false);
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
        const request: LocalDeliveryEditReviewRequest = {
          locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
          revision,
          editGeneration,
        };
        const value = await reviewLocalDeliveryEdit(request);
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
  }, [workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId, revision, editGeneration]);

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
    if (!review || !form || !evaluation || actionRef.current || !evaluation.valid) return;
    const target = review;
    const { changes } = buildRevisionChanges(target, form);
    actionRef.current = true;
    setSaving(true);
    setActionError(null);
    try {
      const request: SaveLocalDeliveryEditRequest = {
        locator: { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId },
        revision: target.revision,
        editGeneration: target.editGeneration,
        changes,
      };
      const result: LocalDeliveryEditResultVm = await saveLocalDeliveryEdit(request);
      actionRef.current = false;
      if (!mountedRef.current) return;
      setSaving(false);
      onSaved(result.delivery);
      onClose();
    } catch (error) {
      actionRef.current = false;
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
        data-testid="delivery-edit-sheet"
        aria-describedby={undefined}
        closeLabel={t('common.close')}
        resizeStorageKey="remote-delivery-edit"
        minSize={320}
        defaultSize={520}
        maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
      >
        <SheetHeader className="shrink-0 pr-12">
          <SheetTitle className="[overflow-wrap:anywhere]">{t('remote.edit.reviewTitle')}</SheetTitle>
        </SheetHeader>
        <div className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
          {state.status === 'loading' && (
            <p role="status" className="flex items-center gap-2 text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />{t('remote.edit.loading')}
            </p>
          )}
          {state.status === 'failed' && <EditFailure error={state.error} retry={load} />}
          {review && form && evaluation && (
            <DeliveryRevisionForm
              testIdPrefix="delivery-edit"
              messageNamespace="remote.edit"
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
              <p role="alert" data-testid="delivery-edit-error" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
                {displayAppError(t, actionError)}
              </p>
            )}
            {evaluation.hasFormatIssue && (
              <p role="alert" data-testid="delivery-edit-validation" className="min-w-0 text-xs text-destructive [overflow-wrap:anywhere]">
                {t('remote.edit.invalidFormat')}
              </p>
            )}
            {evaluation.formatValid && !evaluation.changed && (
              <p data-testid="delivery-edit-no-changes" className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">
                {t('remote.edit.noChanges')}
              </p>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button
                type="button"
                variant="outline"
                data-testid="delivery-edit-discard"
                disabled={busy}
                onClick={onClose}
              >
                {t('remote.edit.discard')}
              </Button>
              <Button
                type="button"
                data-testid="delivery-edit-save"
                disabled={!evaluation.valid || busy}
                onClick={() => void save()}
              >
                {saving && <Loader2 className="animate-spin" />}
                {saving ? t('remote.edit.saving') : t('remote.edit.save')}
              </Button>
            </div>
          </div>
        )}
      </SheetContent>
    </Sheet>
  );
}

function EditFailure({ error, retry }: { error: unknown; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center gap-2">
    <p role="alert" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {t('remote.edit.reviewFailed')} {displayAppError(t, error)}
    </p>
    <Button type="button" variant="outline" size="sm" data-testid="delivery-edit-retry" onClick={retry}>
      {t('common.retry')}
    </Button>
  </div>;
}
