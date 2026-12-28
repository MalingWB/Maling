import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { useStableCallbacks } from '@/hooks/use-stable-callbacks';
import { RefreshSingleFlight } from '@/lib/refresh-single-flight';
import { reviewLocalDelivery, submitLocalDelivery, exportLocalDeliveryFile, pickSaveDestination } from '@/api';
import { displayAppError } from '@/i18n';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { remoteDeliveryFileWorkspaceResourceKey, useOptionalRightWorkspaceCommands } from '@/components/workspace/right-workspace-context';
import type { LocalDeliveryDraftVm, RemoteQueueLocator, RemoteSubmissionOutcomeVm } from '@/types';
import {
  DELIVERY_FOOTER_CLASS, DELIVERY_SCROLL_CLASS, DeliveryAttachments, DeliveryErrorLine, type DeliveryAttachmentActions,
} from './DeliveryAttachments';
import { canSubmit, errorCode, stopError } from './deliveryRevisionModel';
import { readFailure, type AccessLost } from './remoteTaskReads';
import type { DeliveryPreviewResource } from '@/components/workspace/files/ConversationAssetWorkspacePanel';

const AssetPreview = lazy(() => import('@/components/workspace/files/ConversationAssetWorkspacePanel')
  .then(module => ({ default: module.ConversationAssetWorkspacePanel })));

export interface RemoteDeliverySheetProps {
  locator: RemoteQueueLocator;
  revision: number;
  onAccepted?: () => void;
  staleAfterChange?: boolean;
  readOnly?: boolean;
  onClose: () => void;
  onStale?: () => void;
  onAccessLost?: AccessLost;
}

type SheetState =
  | { stage: 'loading'; draft?: LocalDeliveryDraftVm }
  | { stage: 'failed'; error: unknown }
  | { stage: 'review'; draft: LocalDeliveryDraftVm; error: unknown; submitting: boolean };

/** The caller keys this sheet by registration and revision. No local copy is editable. */
export function RemoteDeliverySheet(props: RemoteDeliverySheetProps) {
  const { t } = useTranslation();
  const workspace = useOptionalRightWorkspaceCommands();
  const handlers = useStableCallbacks({
    onClose: props.onClose, onStale: props.onStale ?? props.onClose, onAccessLost: props.onAccessLost,
  });
  const [target] = useState(() => ({ locator: props.locator, revision: props.revision }));
  const [reads] = useState(() => new RefreshSingleFlight());
  const [state, setState] = useState<SheetState>({ stage: 'loading' });
  const sequence = useRef(0);
  const writing = useRef(false);
  useLayoutEffect(() => () => { ++sequence.current; }, []);

  // A rejected IPC can still have uploaded files or created defects. Read the stored outcome
  // before enabling any further action rather than assuming the previous draft is still valid.
  const load = useCallback(async (failure: unknown = null, recheckPermission = false) => {
    const token = ++sequence.current;
    setState(previous => recheckPermission && previous.stage === 'review'
      ? { stage: 'loading', draft: previous.draft } : { stage: 'loading' });
    try {
      const draft = await reads.run(String(target.revision), () => reviewLocalDelivery(target), recheckPermission || failure !== null);
      if (sequence.current !== token) return;
      if (draft.remoteTaskId !== target.locator.remoteTaskId || draft.revision !== target.revision) {
        handlers.onStale();
        return;
      }
      setState({ stage: 'review', draft, error: failure, submitting: false });
    } catch (error) {
      if (sequence.current !== token) return;
      if (errorCode(error) === 'delivery.conflict') return handlers.onStale();
      setState({ stage: 'failed', error });
      readFailure(error, handlers.onAccessLost);
    }
  }, [target, reads, handlers]);
  useEffect(() => { void load(); }, [load]);

  // A follow-up can finish without replacing the draft. Recheck the same revision once
  // on restored access; an active submit owns its own result and recovery read.
  const wasReadOnly = useRef(props.readOnly);
  useLayoutEffect(() => {
    const restored = wasReadOnly.current && !props.readOnly;
    wasReadOnly.current = props.readOnly;
    if (restored && !writing.current) void load(null, true);
  }, [props.readOnly, load]);

  const draft = state.stage === 'failed' ? null : state.draft;
  const busy = state.stage === 'review' && state.submitting;
  const stale = draft?.staleAfterChange || props.staleAfterChange;
  const allowed = state.stage === 'review' && draft && !props.readOnly && !stale && canSubmit(draft);
  async function submit() {
    if (!allowed || !draft || writing.current) return;
    writing.current = true;
    const token = ++sequence.current;
    setState({ stage: 'review', draft, error: null, submitting: true });
    try {
      const next = await submitLocalDelivery(target);
      if (token !== sequence.current) return;
      if (next.submission.state === 'accepted') {
        props.onAccepted?.();
        handlers.onClose();
      } else setState({ stage: 'review', draft: next, error: null, submitting: false });
    } catch (error) {
      if (token !== sequence.current) return;
      readFailure(error, handlers.onAccessLost);
      await load(error);
    } finally {
      writing.current = false;
    }
  }

  const [preview, setPreview] = useState<DeliveryPreviewResource | null>(null);
  const attachmentActions: DeliveryAttachmentActions = {
    preview: attachment => {
      const delivery = { ...target, field: attachment.field };
      const resource: DeliveryPreviewResource = { assetKind: 'remote-delivery-file', name: attachment.name,
        key: remoteDeliveryFileWorkspaceResourceKey(delivery), delivery };
      if (!workspace?.scopeKey) return setPreview(resource);
      void workspace.openResource({ ...resource, kind: 'conversation-asset', scopeKey: workspace.scopeKey,
        title: attachment.name, attention: false, path: null });
      handlers.onClose();
    },
    saveAs: async (attachment) => {
      if (!draft) return;
      const destination = await pickSaveDestination(attachment.name);
      if (destination === null) return;
      await exportLocalDeliveryFile({ locator: target.locator, revision: draft.revision, field: attachment.field, destination });
    },
  };
  return (
    <Sheet open onOpenChange={open => { if (!open && !writing.current) handlers.onClose(); }}>
      <SheetContent
        data-testid="remote-delivery-sheet"
        aria-describedby={undefined}
        closeLabel={t('common.close')}
        resizeStorageKey="remote-delivery"
        minSize={320}
        defaultSize={520}
        maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
      >
        <SheetHeader className="shrink-0 flex-row items-center pr-12">
          {preview && <Button type="button" variant="ghost" size="sm" data-testid="remote-delivery-preview-back"
            onClick={() => setPreview(null)}>{t('common.back')}</Button>}
          <SheetTitle className="min-w-0 [overflow-wrap:anywhere]">{t('remote.delivery.reviewTitle')}</SheetTitle>
        </SheetHeader>
        {preview && <Suspense fallback={<p role="status" className="p-4 text-sm text-muted-foreground">{t('turnFiles.loading')}</p>}>
          <AssetPreview resource={preview} />
        </Suspense>}
        <div hidden={!!preview} data-testid="remote-delivery-scroll" className={DELIVERY_SCROLL_CLASS}>
          {state.stage === 'loading' && <p role="status" className="flex items-center gap-2 text-muted-foreground">
            <Loader2 className="size-4 animate-spin" />{t('remote.delivery.loading')}
          </p>}
          {state.stage === 'failed' && <SheetFailure error={state.error} retry={() => void load()} />}
          {draft && <>
            <SubmissionStatus submission={draft.submission} />
            <DraftSummary draft={draft} attachmentActions={attachmentActions} disabled={busy} />
          </>}
        </div>
        {!preview && state.stage === 'review' && draft && <div className={DELIVERY_FOOTER_CLASS}>
          {state.error !== null && <DeliveryErrorLine error={state.error} />}
          {stale && <p role="alert" className="text-sm text-destructive">{t('errors.delivery.stale_after_change')}</p>}
          {draft.submission.state === 'none' && (allowed || stale) && <div className="flex flex-wrap items-center justify-end gap-2">
            <Button type="button" data-testid="remote-delivery-submit" disabled={busy || !allowed} onClick={() => void submit()}>
              {busy && <Loader2 className="animate-spin" />}
              {t(busy ? 'remote.delivery.submitting' : 'remote.delivery.submit')}
            </Button>
          </div>}
        </div>}
      </SheetContent>
    </Sheet>
  );
}

function SubmissionStatus({ submission }: { submission: RemoteSubmissionOutcomeVm }) {
  const { t } = useTranslation();
  if (submission.state === 'none') return null;
  const qualifier = submission.step === 'upload' && submission.field ? ` (${submission.field})`
    : submission.step === 'create_defect' && submission.ordinal !== undefined ? ` #${submission.ordinal + 1}` : '';
  const reason = stopError(submission.detail);
  return <div className="min-w-0 space-y-1 text-xs text-muted-foreground">
    <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
      <Badge variant="secondary" className="text-xs font-normal">{t(`remote.pending.state.${submission.state}`)}</Badge>
      {submission.step && <span className="min-w-0 break-words">
        {t(`remote.pending.step.${submission.step}`)}{qualifier}
      </span>}
    </div>
    {reason && <p className="min-w-0 [overflow-wrap:anywhere]">{displayAppError(t, reason)}</p>}
    {(submission.state === 'failed' || submission.state === 'unknown')
      && submission.detail?.code !== 'delivery.released' && submission.detail?.code !== 'delivery.remote_ended'
      && <p>{t('remote.queue.resultUnknown')}</p>}
  </div>;
}

function SheetFailure({ error, retry }: { error: unknown; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center gap-2">
    <p role="alert" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {t('remote.delivery.reviewFailed')} {displayAppError(t, error)}
    </p>
    <Button type="button" variant="outline" size="sm" data-testid="remote-delivery-retry" onClick={retry}>
      {t('common.retry')}
    </Button>
  </div>;
}

/** The read-only projection of the draft, for the review layer. */
function DraftSummary({ draft, attachmentActions, disabled }: {
  draft: LocalDeliveryDraftVm; attachmentActions: DeliveryAttachmentActions; disabled: boolean;
}) {
  const { t } = useTranslation();
  const { conclusion } = draft;
  const blocked = draft.blockCategory !== undefined || Boolean(draft.blockIssueId);
  return <div className="space-y-5">
    <dl className="space-y-3">
      {draft.missingResult && <p className="text-muted-foreground">{t('remote.queue.resultMissing')}</p>}
      {conclusion && <div className="flex min-w-0 flex-wrap items-center gap-2">
        <dt className="text-xs font-medium text-muted-foreground">{t('remote.pending.conclusionLabel')}</dt>
        <dd><Badge variant={conclusion === 'pass' ? 'default' : conclusion === 'fail' ? 'destructive' : 'secondary'}
          className="text-xs font-normal">{t(`remote.pending.conclusion.${conclusion}`)}</Badge></dd>
      </div>}
      {(draft.reason || blocked) && <div>
        <dt className="mb-1 text-xs font-medium text-muted-foreground">{t('remote.pending.reasonLabel')}</dt>
        <dd className="space-y-1">
          {draft.reason && <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{draft.reason}</p>}
          {blocked && <p className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs">
            {draft.blockCategory !== undefined && <Badge variant="outline" className="text-xs font-normal">
              {t(`remote.pending.blockCategory.${draft.blockCategory}`)}
            </Badge>}
            {draft.blockIssueId && <span className="min-w-0 whitespace-pre-wrap break-all text-muted-foreground [overflow-wrap:anywhere]">
              {draft.blockIssueId}
            </span>}
          </p>}
        </dd>
      </div>}
      {draft.note && <div>
        <dt className="mb-1 text-xs font-medium text-muted-foreground">{t('remote.pending.noteLabel')}</dt>
        <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]">{draft.note}</dd>
      </div>}
    </dl>

    {draft.fields.length > 0 && <section className="space-y-2">
      <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.fieldsLabel')}</h3>
      <dl className="space-y-2">
        {draft.fields.map((field, index) => <div key={`${field.key}\u0000${index}`} className="min-w-0">
          <dt className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
            <span className="break-words font-medium">{field.name ?? field.key}</span>
          </dt>
          <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]">
            {field.current === undefined ? '—' : String(field.current)}
          </dd>
        </div>)}
      </dl>
    </section>}
    <DeliveryAttachments attachments={draft.attachments} retired={draft.submission.state === 'accepted'} disabled={disabled} actions={attachmentActions} />

    {draft.defects.length > 0 && <section className="space-y-2">
      <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.defectsLabel')}</h3>
      <ul className="space-y-2">
        {draft.defects.map(defect => <li key={`${defect.ordinal}\u0000${defect.title}`} className="min-w-0 space-y-0.5">
          <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
            <span className="shrink-0 text-xs tabular-nums text-muted-foreground">#{defect.ordinal + 1}</span>
            <span className="min-w-0 break-words">{defect.title}</span>
          </p>
          {defect.description && <p data-testid={`remote-delivery-defect-description-${defect.ordinal}`}
            className="whitespace-pre-wrap text-xs text-muted-foreground [overflow-wrap:anywhere]">{defect.description}</p>}
          <p className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
            <span>{t(`remote.pending.defectSeverity.${defect.severity}`)}</span>
            <span>{t(`remote.pending.foundStage.${defect.foundStage}`)}</span>
          </p>
        </li>)}
      </ul>
    </section>}
    {draft.created.length > 0 && <ul className="space-y-1 text-xs text-muted-foreground">
      {draft.created.map((fact, index) => <li key={index} className="min-w-0 [overflow-wrap:anywhere]">
        {t(fact.kind === 'upload' ? 'remote.delivery.factUploaded' : 'remote.delivery.factCreated',
          fact.kind === 'upload' ? { field: fact.field } : { ordinal: fact.ordinal + 1, title: fact.title })}
      </li>)}
    </ul>}
    <section className="space-y-2">
      <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.referencesLabel')}</h3>
      {draft.bugIds.length > 0 ? <ul className="space-y-1">
        {draft.bugIds.map((bugId, index) => <li key={`${bugId}\u0000${index}`} className="break-all font-mono text-xs">{bugId}</li>)}
      </ul> : <p className="text-xs text-muted-foreground">{t('remote.delivery.noReferences')}</p>}
      {draft.bugIdCount > draft.bugIds.length && <p className="text-xs text-muted-foreground">
        {t('remote.pending.referencesMore', { count: draft.bugIdCount, shown: draft.bugIds.length })}
      </p>}
    </section>
  </div>;
}
