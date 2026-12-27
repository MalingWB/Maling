import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2, Pencil } from 'lucide-react';
import { useStableCallbacks } from '@/hooks/use-stable-callbacks';
import { RefreshSingleFlight } from '@/lib/refresh-single-flight';
import { cn } from '@/lib/utils';
import {
  confirmLocalDeliveryDefects, revokeLocalDeliveryDefects, reviewLocalDelivery, saveLocalDelivery, submitLocalDelivery,
  exportLocalDeliveryFile, pickSaveDestination,
} from '@/api';
import { displayAppError } from '@/i18n';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { remoteDeliveryFileWorkspaceResourceKey, useOptionalRightWorkspaceCommands } from '@/components/workspace/right-workspace-context';
import type {
  DraftInput, LocalDeliveryDraftVm, RemoteBoardTaskVm, RemoteDeliveryOutcomeVm, RemoteQueueLocator, RemoteTaskGroupVm,
} from '@/types';
import {
  DELIVERY_FOOTER_CLASS, DELIVERY_SCROLL_CLASS, DeliveryAttachments, DeliveryErrorLine, DeliveryRevisionForm,
  type DeliveryAttachmentActions,
} from './DeliveryRevisionForm';
import {
  canEdit, canSubmit, deliveryOutcome, errorCode, mayDuplicate, stopError, willCreateDefect, type SubmissionState,
} from './deliveryRevisionModel';
import { readFailure, type AccessLost } from './remoteTaskReads';

export interface RemoteDeliverySheetProps {
  locator: RemoteQueueLocator;
  revision: number;
  /** The layer the entry opens on; an edit entry falls back to review for a draft that cannot be written. */
  stage: 'review' | 'edit';
  /** Only the pending list knows the task behind a row and shows it under the title. */
  identity?: { group: RemoteTaskGroupVm; task: RemoteBoardTaskVm };
  onClose: () => void;
  /** The draft was replaced; the caller drops its reference to it. */
  onStale?: () => void;
  /** A save returned the new draft. */
  onSaved?: (delivery: RemoteDeliveryOutcomeVm) => void;
  /** A submit returned: accepted, failed or unknown alike. */
  onSubmitted?: (delivery: RemoteDeliveryOutcomeVm) => void;
  onAccessLost?: AccessLost;
}

type SheetAction = 'save' | 'confirm' | 'revoke' | 'submit';
type SheetStage = 'review' | 'edit';

/** The one state of the sheet; both layers read the draft from it. */
interface SheetState {
  stage: 'loading' | 'failed' | SheetStage;
  /** 权威稿；写成功后整体替换。读稿失败时留着上一份，只为记住重试时要读的版本。 */
  draft: LocalDeliveryDraftVm | null;
  error: unknown;
  /** 非空即忙碌，所有写入口禁用。 */
  action: SheetAction | null;
}

const CONFLICT = 'delivery.conflict';

export function RemoteDeliverySheet(props: RemoteDeliverySheetProps) {
  const { stage: entry, identity } = props;
  const { t } = useTranslation();
  // Null scope on a page without a right workspace (the board): the files can only be saved or opened remotely.
  const workspace = useOptionalRightWorkspaceCommands();
  const handlers = useStableCallbacks({
    onClose: props.onClose, onStale: props.onStale, onSaved: props.onSaved, onSubmitted: props.onSubmitted, onAccessLost: props.onAccessLost,
  });
  // The entry names the revision to read first. A save hands back a newer draft, but the entry stays
  // the same, so a parent reporting that new revision must not make the sheet read again.
  const [target] = useState(() => ({ locator: props.locator, revision: props.revision }));
  const [reads] = useState(() => new RefreshSingleFlight());
  const [state, setState] = useState<SheetState>({ stage: 'loading', draft: null, error: null, action: null });
  // Handlers read the draft from here, never from the render that created them: a write or a
  // reread after a save names the new revision, not the one the sheet was opened with.
  const latest = useRef(state);
  latest.current = state;
  const actionRef = useRef<SheetAction | null>(null);
  const sequenceRef = useRef(0);
  const mountedRef = useRef(true);
  const requestedStage = useRef<SheetStage>(entry);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const savedScroll = useRef(0);
  const restoreScroll = useRef(false);
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; sequenceRef.current += 1; };
  }, []);

  /** Rereads the draft. `carried` is a failure to keep showing once the draft is back; `settled`
   *  hands the reread submission to the caller, as after a submit that was not accepted. */
  const load = useCallback((requested: SheetStage, carried: unknown = null, settled = false) => {
    const current = ++sequenceRef.current;
    requestedStage.current = requested;
    actionRef.current = null;
    setState(previous => ({ ...previous, stage: 'loading', error: carried, action: null }));
    void (async () => {
      try {
        const revision = latest.current.draft?.revision ?? target.revision;
        const draft = await reads.run(String(revision), () => reviewLocalDelivery({ ...target, revision }), settled);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        setState({ stage: requested === 'edit' && canEdit(draft) ? 'edit' : 'review', draft, error: carried, action: null });
        if (settled) handlers.onSubmitted(deliveryOutcome(draft));
      } catch (error) {
        if (!mountedRef.current || current !== sequenceRef.current) return;
        // A replaced draft has no current version to show: the caller drops its reference to it.
        if (errorCode(error) === CONFLICT) {
          handlers.onStale();
          return;
        }
        // Settle before reporting: a sheet that stays on screen must not be left loading.
        setState(previous => ({ ...previous, stage: 'failed', error, action: null }));
        readFailure(error, handlers.onAccessLost);
      }
    })();
  }, [target, handlers, reads]);

  useEffect(() => { load(entry); }, [entry, load]);

  function settle(patch: Partial<SheetState>) {
    actionRef.current = null;
    setState(previous => ({ ...previous, action: null, ...patch }));
  }
  function begin(action: SheetAction) {
    if (actionRef.current !== null) return false;
    actionRef.current = action;
    setState(previous => ({ ...previous, action, error: null }));
    return true;
  }

  // A failed write settles before it reports the lost access, so a sheet that stays is never left
  // busy. A conflict rereads the replaced draft; anything else stays as an error where it happened.
  function failWrite(error: unknown, requested: SheetStage) {
    if (errorCode(error) === CONFLICT) load(requested);
    else settle({ error });
    readFailure(error, handlers.onAccessLost);
  }

  async function save(input: DraftInput) {
    const draft = latest.current.draft;
    if (!draft || !begin('save')) return;
    try {
      const saved = await saveLocalDelivery({ locator: target.locator, revision: draft.revision, draft: input });
      if (!mountedRef.current) return;
      settle({ stage: 'review', draft: saved, error: null });
      handlers.onSaved(deliveryOutcome(saved));
    } catch (error) {
      if (mountedRef.current) failWrite(error, 'edit');
    }
  }

  async function toggleConfirmation() {
    const draft = latest.current.draft;
    if (!draft || draft.defects.length === 0 || !begin(draft.confirmed ? 'revoke' : 'confirm')) return;
    const write = draft.confirmed ? revokeLocalDeliveryDefects : confirmLocalDeliveryDefects;
    try {
      const next = await write({ locator: target.locator, revision: draft.revision });
      if (!mountedRef.current) return;
      settle({ draft: next, error: null });
    } catch (error) {
      if (mountedRef.current) failWrite(error, 'review');
    }
  }

  async function submit() {
    const draft = latest.current.draft;
    if (!draft || !canSubmit(draft) || !begin('submit')) return;
    try {
      const next = await submitLocalDelivery({ locator: target.locator, revision: draft.revision });
      if (!mountedRef.current) return;
      actionRef.current = null;
      handlers.onSubmitted(deliveryOutcome(next));
      handlers.onClose();
    } catch (error) {
      if (!mountedRef.current) return;
      // The submission settled without being accepted (a local stop is stored as failed before its
      // error returns): reread to show its reason and hand the result to the caller.
      const code = errorCode(error);
      load('review', code === CONFLICT || code === 'delivery.confirmation_required' ? null : error, true);
      readFailure(error, handlers.onAccessLost);
    }
  }

  function edit() {
    const draft = latest.current.draft;
    if (!draft || !canEdit(draft) || actionRef.current !== null) return;
    savedScroll.current = scrollRef.current?.scrollTop ?? 0;
    setState(previous => ({ ...previous, stage: 'edit', error: null }));
  }
  function back() {
    if (actionRef.current !== null) return;
    restoreScroll.current = true;
    setState(previous => ({ ...previous, stage: 'review', error: null }));
  }
  // The review layer comes back as a new scroll area: put it where the user left it.
  useLayoutEffect(() => {
    if (state.stage !== 'review' || !restoreScroll.current) return;
    restoreScroll.current = false;
    if (scrollRef.current) scrollRef.current.scrollTop = savedScroll.current;
  }, [state.stage]);
  // Typing clears a save error; with none shown the state object stays and nothing above re-renders.
  const clearError = useCallback(() => {
    setState(previous => previous.error === null ? previous : { ...previous, error: null });
  }, []);

  const { draft, stage, action } = state;
  const editing = stage === 'edit' && draft !== null;
  const reviewing = stage === 'review' && draft !== null;
  // Only a draft that can be written is waiting for a confirmation.
  const confirmRequired = reviewing && canEdit(draft) && draft.defects.length > 0 && !draft.confirmed;
  const busy = action !== null;
  // The review offers preview and save alike at every entry that opens the sheet.
  const scopeKey = workspace?.scopeKey ?? null;
  const attachmentActions: DeliveryAttachmentActions = {
    ...(workspace && scopeKey && draft && {
      preview: (attachment) => {
        const delivery = { locator: target.locator, revision: draft.revision, field: attachment.field };
        void workspace.openResource({
          kind: 'conversation-asset', assetKind: 'remote-delivery-file', key: remoteDeliveryFileWorkspaceResourceKey(delivery),
          scopeKey, title: attachment.name, attention: false, name: attachment.name, path: null, delivery,
        });
        // The sheet covers the right workspace: close it so the file is where the user looks.
        handlers.onClose();
      },
    }),
    saveAs: async (attachment) => {
      if (!draft) return;
      const destination = await pickSaveDestination(attachment.name);
      if (destination === null) return;
      await exportLocalDeliveryFile({ locator: target.locator, revision: draft.revision, field: attachment.field, destination });
    },
  };
  // Previewing closes the sheet, which would drop what the user typed: the editor only saves.
  const editorActions: DeliveryAttachmentActions = { saveAs: attachmentActions.saveAs };
  return (
    <Sheet open onOpenChange={open => { if (!open && actionRef.current === null) handlers.onClose(); }}>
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
        <SheetHeader className="shrink-0 pr-12">
          <SheetTitle className="[overflow-wrap:anywhere]">
            {t(editing ? 'remote.delivery.editTitle' : 'remote.delivery.reviewTitle')}
          </SheetTitle>
          {identity && <SheetIdentity identity={identity} />}
        </SheetHeader>
        {draft && stage !== 'failed' && <SubmissionStatus submission={draft.submission} warnDuplicate
          className="shrink-0 border-b border-border/60 px-4 pb-3" />}
        {editing && <DeliveryRevisionForm draft={draft} busy={busy} error={state.error} attachmentActions={editorActions}
          onSave={input => void save(input)} onBack={back} onClearError={clearError} />}
        {!editing && <div ref={scrollRef} data-testid="remote-delivery-scroll" className={DELIVERY_SCROLL_CLASS}>
          {stage === 'loading' && <p role="status" className="flex items-center gap-2 text-muted-foreground">
            <Loader2 className="size-4 animate-spin" />{t('remote.delivery.loading')}
          </p>}
          {stage === 'failed' && <SheetFailure error={state.error} retry={() => load(requestedStage.current)} />}
          {reviewing && <DraftSummary draft={draft} attachmentActions={attachmentActions} disabled={busy} />}
        </div>}
        {reviewing && <div className={DELIVERY_FOOTER_CLASS}>
          {state.error !== null && <DeliveryErrorLine error={state.error} />}
          {!canEdit(draft) && <p data-testid="remote-delivery-read-only"
            className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">{t('remote.delivery.readOnly')}</p>}
          {confirmRequired && <p id="remote-delivery-confirm-required"
            className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">{t('remote.delivery.confirmRequired')}</p>}
          {/* The desktop says whether a submission can still be started. A result that cannot be
              resubmitted is only reviewed here; its files stay readable. */}
          {draft.resubmittable && <div className="flex flex-wrap items-center justify-end gap-2">
            <Button type="button" variant="outline" data-testid="remote-delivery-edit" disabled={busy || !canEdit(draft)} onClick={edit}>
              <Pencil />{t('remote.delivery.edit')}
            </Button>
            {draft.defects.length > 0 && <Button type="button" variant="outline" data-testid="remote-delivery-confirm"
              disabled={busy || !canEdit(draft)} onClick={() => void toggleConfirmation()}>
              {(action === 'confirm' || action === 'revoke') && <Loader2 className="animate-spin" />}
              {action === 'confirm' ? t('remote.delivery.confirming')
                : action === 'revoke' ? t('remote.delivery.revoking')
                  : draft.confirmed ? t('remote.delivery.revokeDefects') : t('remote.delivery.confirmDefects')}
            </Button>}
            <Button type="button" data-testid="remote-delivery-submit" disabled={busy || !canSubmit(draft)}
              aria-describedby={confirmRequired ? 'remote-delivery-confirm-required' : undefined} onClick={() => void submit()}>
              {action === 'submit' && <Loader2 className="animate-spin" />}
              {action === 'submit' ? t('remote.delivery.submitting')
                : draft.submission.state === 'failed' ? t('remote.delivery.resubmit') : t('remote.delivery.submit')}
            </Button>
          </div>}
        </div>}
      </SheetContent>
    </Sheet>
  );
}

/** Why a submission is not accepted; the pending rows and the sheet show the same reading.
 *  Ordinals are zero-based on the desktop and shown the way the defect list shows them. Only the
 *  sheet (`warnDuplicate`) spells out a possible duplicate: a row under "to verify" already asks
 *  for it. A released delivery shows its own explanation instead of that warning. */
export function SubmissionStatus({ submission, warnDuplicate = false, className }: {
  submission: SubmissionState; warnDuplicate?: boolean; className?: string;
}) {
  const { t } = useTranslation();
  if (submission.state === 'none') return null;
  const qualifier = submission.step === 'upload' && submission.field ? ` (${submission.field})`
    : submission.step === 'create_defect' && submission.ordinal !== undefined ? ` #${submission.ordinal + 1}` : '';
  const reason = stopError(submission.detail);
  return <div className={cn('min-w-0 space-y-1 text-xs text-muted-foreground', className)}>
    <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
      <Badge variant="secondary" className="text-xs font-normal">{t(`remote.pending.state.${submission.state}`)}</Badge>
      {submission.step && <span className="min-w-0 break-words">
        {t(`remote.pending.step.${submission.step}`)}{qualifier}
      </span>}
    </div>
    {reason && <p className="min-w-0 [overflow-wrap:anywhere]">{displayAppError(t, reason)}</p>}
    {warnDuplicate && mayDuplicate(submission) && <p data-testid="remote-delivery-may-duplicate"
      className="font-medium text-amber-600 dark:text-amber-400">{t('remote.delivery.mayDuplicate')}</p>}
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

function SheetIdentity({ identity }: { identity: NonNullable<RemoteDeliverySheetProps['identity']> }) {
  const { t } = useTranslation();
  const { group, task } = identity;
  return <div className="min-w-0 space-y-0.5 text-sm font-normal">
    <p className="min-w-0 break-words">
      {group.issueKey && <span className="mr-2 break-all text-xs font-medium text-muted-foreground">{group.issueKey}</span>}
      {group.issueTitle || task.remoteTaskId}
    </p>
    <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs text-muted-foreground">
      <span className="min-w-0 break-words">{task.nodeName}</span>
      {task.round > 0 && <span className="shrink-0 tabular-nums">{t('remote.queue.round', { round: task.round })}</span>}
      {task.agentName && <span className="min-w-0 break-words">{task.agentName}</span>}
      {group.issueTitle && <span className="min-w-0 break-all">{task.remoteTaskId}</span>}
    </p>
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
            <span className="text-xs text-muted-foreground">{t(`remote.delivery.fieldKind.${field.kind}`)}</span>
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
            {willCreateDefect(draft, defect) && <Badge variant="outline" data-testid={`remote-delivery-defect-create-${defect.ordinal}`}
              className="text-xs font-normal">{t('remote.delivery.willCreate')}</Badge>}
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
