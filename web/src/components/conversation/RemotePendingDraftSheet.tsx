import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { getLocalPendingDraft } from '@/api';
import { displayAppError } from '@/i18n';
import { formatSize } from '@/lib/attachment-service';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import type {
  LocalPendingDraftQuery, LocalPendingDraftVm, LocalPendingItemVm, RemoteBoardTaskVm, RemoteTaskGroupVm,
} from '@/types';
import { readFailure, type AccessLost } from './remoteTaskReads';

export type SubmissionItem = Extract<LocalPendingItemVm, { kind: 'submission' }>;

export interface TaskIdentity {
  group: RemoteTaskGroupVm;
  task: RemoteBoardTaskVm;
}

export interface RemotePendingDraftSheetProps {
  workspaceId: string;
  bindingGeneration: number;
  registrationId?: string;
  item: SubmissionItem;
  identity?: TaskIdentity;
  onClose: () => void;
  onStale: () => void;
  onAccessLost: AccessLost;
}

type DraftFailureKind = 'stale' | 'corrupt' | 'unavailable' | 'error';

type DraftState =
  | { status: 'loading' }
  | { status: 'ready'; value: LocalPendingDraftVm }
  | { status: 'failed'; kind: DraftFailureKind; error?: unknown };

function failureCode(error: unknown) {
  if (!error || typeof error !== 'object' || !('code' in error)) return null;
  const code = (error as { code?: unknown }).code;
  return typeof code === 'string' ? code : null;
}

export function RemotePendingDraftSheet(props: RemotePendingDraftSheetProps) {
  const { workspaceId, bindingGeneration, registrationId, item, identity, onClose, onStale, onAccessLost } = props;
  const { t } = useTranslation();
  const [state, setState] = useState<DraftState>({ status: 'loading' });
  const sequenceRef = useRef(0);
  const mountedRef = useRef(true);
  const staleHandledRef = useRef(false);
  const onStaleRef = useRef(onStale);
  const onAccessLostRef = useRef(onAccessLost);
  useLayoutEffect(() => {
    onStaleRef.current = onStale;
    onAccessLostRef.current = onAccessLost;
  });
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      sequenceRef.current += 1;
    };
  }, []);

  const {
    remoteTaskId, operationId, revision, step, field, ordinal,
  } = item;
  const load = useCallback(() => {
    const current = ++sequenceRef.current;
    setState({ status: 'loading' });
    const query: LocalPendingDraftQuery = {
      workspaceId,
      bindingGeneration,
      ...(registrationId ? { registrationId } : {}),
      remoteTaskId,
      operationId,
      revision,
      step,
      ...(step === 'upload' && field !== undefined ? { field } : {}),
      ...(step === 'create_defect' && ordinal !== undefined ? { ordinal } : {}),
    };
    void (async () => {
      try {
        const value = await getLocalPendingDraft(query);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        setState({ status: 'ready', value });
      } catch (error) {
        if (!mountedRef.current || current !== sequenceRef.current) return;
        const code = failureCode(error);
        readFailure(error, onAccessLostRef.current);
        if (!mountedRef.current || current !== sequenceRef.current) return;
        if (code === 'delivery.conflict') {
          setState({ status: 'failed', kind: 'stale' });
          if (!staleHandledRef.current) {
            staleHandledRef.current = true;
            onStaleRef.current();
          }
          return;
        }
        if (code === 'delivery.corrupt') {
          setState({ status: 'failed', kind: 'corrupt', error });
          return;
        }
        if (code === 'multica.node-delivery-unavailable' || code === 'multica.runtime-offline') {
          setState({ status: 'failed', kind: 'unavailable', error });
          return;
        }
        setState({ status: 'failed', kind: 'error', error });
      }
    })();
  }, [workspaceId, bindingGeneration, registrationId, remoteTaskId, operationId, revision, step, field, ordinal]);

  useEffect(() => { load(); }, [load]);

  return (
    <Sheet open onOpenChange={open => { if (!open) onClose(); }}>
      <SheetContent
        data-testid="local-pending-draft-sheet"
        aria-describedby={undefined}
        closeLabel={t('common.close')}
        resizeStorageKey="remote-pending-draft"
        minSize={320}
        defaultSize={520}
        maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
      >
        <SheetHeader className="shrink-0 pr-12">
          <SheetTitle className="[overflow-wrap:anywhere]">{t('remote.pending.draftTitle')}</SheetTitle>
        </SheetHeader>
        <div className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
          {state.status === 'loading' && (
            <p role="status" className="flex items-center gap-2 text-muted-foreground">
              <Loader2 className="size-4 animate-spin" />{t('remote.pending.draftLoading')}
            </p>
          )}
          {state.status === 'failed' && state.kind === 'corrupt' && (
            <DraftFailure message={t('remote.pending.corrupt')} retry={load} />
          )}
          {state.status === 'failed' && state.kind === 'unavailable' && (
            <DraftFailure message={t('remote.pending.unavailable')} retry={load} muted />
          )}
          {state.status === 'failed' && state.kind === 'error' && (
            <DraftFailure message={`${t('remote.pending.draftFailed')} ${displayAppError(t, state.error)}`} retry={load} />
          )}
          {state.status === 'ready' && (
            <DraftView draft={state.value} identity={identity} remoteTaskId={remoteTaskId} />
          )}
        </div>
      </SheetContent>
    </Sheet>
  );
}

function DraftFailure({ message, retry, muted = false }: {
  message: string;
  retry: () => void;
  muted?: boolean;
}) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center gap-2">
    <p role="alert" className={muted ? 'min-w-0 text-sm text-muted-foreground' : 'min-w-0 text-sm text-destructive'}>{message}</p>
    <Button type="button" variant="outline" size="sm" data-testid="local-pending-draft-retry" onClick={retry}>
      {t('common.retry')}
    </Button>
  </div>;
}

function DraftTaskIdentity({ identity, remoteTaskId }: { identity?: TaskIdentity; remoteTaskId: string }) {
  const { t } = useTranslation();
  if (!identity) return <p className="min-w-0 break-all font-medium">{remoteTaskId}</p>;
  const { group, task } = identity;
  return <div className="min-w-0 space-y-0.5">
    <h3 className="min-w-0 break-words font-medium">
      {group.issueKey && <span className="mr-2 break-all text-xs font-medium text-muted-foreground">{group.issueKey}</span>}
      {group.issueTitle || remoteTaskId}
    </h3>
    <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs text-muted-foreground">
      <span className="min-w-0 break-words">{task.nodeName}</span>
      {task.round > 0 && <span className="shrink-0 tabular-nums">{t('remote.queue.round', { round: task.round })}</span>}
      {task.agentName && <span className="min-w-0 break-words">{task.agentName}</span>}
      {group.issueTitle && <span className="min-w-0 break-all">{remoteTaskId}</span>}
    </p>
  </div>;
}

function DraftView({ draft, identity, remoteTaskId }: {
  draft: LocalPendingDraftVm;
  identity?: TaskIdentity;
  remoteTaskId: string;
}) {
  const { t } = useTranslation();
  const { operation } = draft;
  const field = operation.step === 'upload' && operation.field ? ` (${operation.field})` : '';
  const ordinal = operation.step === 'create_defect' && operation.ordinal !== undefined ? ` #${operation.ordinal}` : '';
  const hasReasonBlock = Boolean(draft.reason) || draft.blockCategory !== undefined || Boolean(draft.blockIssueId);
  const conclusionVariant = draft.conclusion === 'pass' ? 'default'
    : draft.conclusion === 'fail' ? 'destructive' : 'secondary';
  return <div className="space-y-5">
    <div className="space-y-2">
      <DraftTaskIdentity identity={identity} remoteTaskId={remoteTaskId} />
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
        <Badge variant="secondary" className="text-xs font-normal">{t(`remote.pending.state.${operation.state}`)}</Badge>
        <span className="min-w-0 break-words">
          {t(`remote.pending.step.${operation.step}`)}{field}{ordinal}
        </span>
        <span className="tabular-nums">{t('remote.pending.revision', { revision: draft.revision })}</span>
      </div>
    </div>

    <dl className="space-y-3">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <dt className="text-xs font-medium text-muted-foreground">{t('remote.pending.conclusionLabel')}</dt>
        <dd>
          <Badge variant={conclusionVariant} className="text-xs font-normal">
            {t(`remote.pending.conclusion.${draft.conclusion}`)}
          </Badge>
        </dd>
      </div>
      {hasReasonBlock && (
        <div>
          <dt className="mb-1 text-xs font-medium text-muted-foreground">{t('remote.pending.reasonLabel')}</dt>
          <dd className="space-y-1">
            {draft.reason && <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{draft.reason}</p>}
            {(draft.blockCategory !== undefined || draft.blockIssueId) && (
              <p className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs">
                {draft.blockCategory !== undefined && (
                  <Badge variant="outline" className="text-xs font-normal">
                    {t(`remote.pending.blockCategory.${draft.blockCategory}`)}
                  </Badge>
                )}
                {draft.blockIssueId && (
                  <span className="min-w-0 whitespace-pre-wrap break-all text-muted-foreground [overflow-wrap:anywhere]">
                    {draft.blockIssueId}
                  </span>
                )}
              </p>
            )}
          </dd>
        </div>
      )}
      {draft.note && (
        <div>
          <dt className="mb-1 text-xs font-medium text-muted-foreground">{t('remote.pending.noteLabel')}</dt>
          <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]">{draft.note}</dd>
        </div>
      )}
    </dl>

    {draft.fields.length > 0 && <DraftFields fields={draft.fields} />}
    {draft.attachments.length > 0 && <DraftAttachments attachments={draft.attachments} />}
    {draft.defects.length > 0 && <DraftDefects defects={draft.defects} />}
    {(draft.bugIds.length > 0 || draft.bugIdCount > 0) && (
      <DraftReferences bugIds={draft.bugIds} bugIdCount={draft.bugIdCount} />
    )}
  </div>;
}

function DraftFields({ fields }: { fields: LocalPendingDraftVm['fields'] }) {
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

function DraftAttachments({ attachments }: { attachments: LocalPendingDraftVm['attachments'] }) {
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

function DraftDefects({ defects }: { defects: LocalPendingDraftVm['defects'] }) {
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

function DraftReferences({ bugIds, bugIdCount }: { bugIds: string[]; bugIdCount: number }) {
  const { t } = useTranslation();
  return <section className="space-y-2">
    <h3 className="text-xs font-medium text-muted-foreground">{t('remote.pending.referencesLabel')}</h3>
    {bugIds.length > 0 && (
      <ul className="space-y-1">
        {bugIds.map((bugId, index) => (
          <li key={`${bugId}\u0000${index}`} className="break-all font-mono text-xs">{bugId}</li>
        ))}
      </ul>
    )}
    {bugIdCount > bugIds.length && (
      <p className="text-xs text-muted-foreground">
        {t('remote.pending.referencesMore', { count: bugIdCount, shown: bugIds.length })}
      </p>
    )}
  </section>;
}
