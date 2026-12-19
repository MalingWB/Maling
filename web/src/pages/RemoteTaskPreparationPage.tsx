import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { getMulticaSettings, getRemoteExecutionSummary, getRemoteTaskRequirement, subscribeRemoteSourceSettingsUpdates, subscribeRemoteTaskUpdates } from '@/api';
import { displayAppError } from '@/i18n';
import type { ConversationComposerRemoteBinding } from '@/lib/conversation-composer-draft';
import { useEventDrivenRefresh } from '@/lib/use-event-driven-refresh';
import { hasBlockingTask, NODE_DELIVERY_UNAVAILABLE_KEY } from '@/components/conversation/RemoteTaskBoard';

// A transient navigation intent, not another task lifecycle. Only the user's board click may issue the POST.
export interface RemotePreparation {
  source: string;
  workspaceId: string;
  bindingGeneration: number;
  expectedRuntimeId: string;
  issueId: string;
  target: Promise<{ id: string } | { error: unknown }>;
  dispatched: boolean;
}

export const REMOTE_PREPARATION_TIMEOUT_MS = 30_000;
const PENDING_RECHECK_MS = 3_000;
type PreparationProps = { request: RemotePreparation; onReady(text: string, binding: Omit<ConversationComposerRemoteBinding, 'excludedAttachmentIds'>): void; onBack(): void };
type Problem = ({ key: string } | { error: unknown }) & { recheck: boolean };
function codeOf(error: unknown) {
  return typeof error === 'object' && error !== null && 'code' in error ? error.code : undefined;
}

export function RemoteTaskPreparationPage({ request, onReady, onBack }: PreparationProps) {
  const [id, setId] = useState<string>();
  const [problem, setProblem] = useState<Problem>();
  useLayoutEffect(() => {
    let active = true;
    // A UI deadline is not a transport result. If the same intent is still open, accept a later definitive receipt.
    const timeout = window.setTimeout(() => setProblem({ key: 'remote.taskManagement.receiptPending', recheck: false }), REMOTE_PREPARATION_TIMEOUT_MS);
    void request.target.then(target => {
      if (!active) return;
      window.clearTimeout(timeout);
      if ('id' in target) { setProblem(undefined); setId(target.id); return; }
      setProblem(codeOf(target.error) === 'remote.rerun-unconfirmed'
        ? { key: 'remote.taskManagement.rerunUnconfirmed', recheck: false } : { error: target.error, recheck: false });
    });
    return () => { active = false; window.clearTimeout(timeout); };
  }, [request]);

  if (id && !problem) return <CheckSelectedTask request={request} id={id} onReady={onReady} onBack={onBack} onProblem={setProblem} />;
  return <PreparationStatus problem={problem} onBack={onBack} onRefresh={problem?.recheck ? () => setProblem(undefined) : undefined} />;
}

function CheckSelectedTask({ request, id, onReady, onBack, onProblem }: PreparationProps & { id: string; onProblem(p: Problem): void }) {
  const owner = useRef<AbortController | null>(null);
  const deadline = useRef(0);
  const settingsRevision = useRef(0);
  const checkedRevision = useRef(0);
  const refreshNow = useRef<() => void>(() => {});
  const pendingTimer = useRef<number | undefined>(undefined);
  const clearPendingTimer = () => window.clearTimeout(pendingTimer.current);
  useLayoutEffect(() => {
    const controller = new AbortController();
    owner.current = controller;
    deadline.current = performance.now() + REMOTE_PREPARATION_TIMEOUT_MS;
    const timeout = window.setTimeout(() => {
      if (controller.signal.aborted) return;
      controller.abort();
      onProblem({ key: 'remote.taskManagement.prepareTimeout', recheck: true });
    }, REMOTE_PREPARATION_TIMEOUT_MS);
    return () => { controller.abort(); clearPendingTimer(); window.clearTimeout(timeout); };
  }, [request, id, onProblem]);

  useEventDrivenRefresh(async () => {
    clearPendingTimer();
    const controller = owner.current;
    if (!controller || controller.signal.aborted || document.visibilityState !== 'visible') return;
    const revision = settingsRevision.current;
    const { workspaceId, bindingGeneration, expectedRuntimeId, issueId } = request;
    const fail = (problem: Problem) => { controller.abort(); onProblem(problem); };
    const current = () => {
      if (controller.signal.aborted || revision !== settingsRevision.current || document.visibilityState !== 'visible') return false;
      // A throttled background timer may not have run yet on wake.
      if (performance.now() < deadline.current) return true;
      fail({ key: 'remote.taskManagement.prepareTimeout', recheck: true });
      return false;
    };
    if (!current()) return;
    const expired = () => fail({ key: 'remote.taskManagement.prepareExpired', recheck: false });
    // Some runtimes publish no event when a newly dispatched task first becomes locally visible.
    // Schedule just one subsequent summary read, only after an inconclusive read has finished.
    const waitForPending = () => { pendingTimer.current = window.setTimeout(() => refreshNow.current(), PENDING_RECHECK_MS); };
    try {
      if (checkedRevision.current !== revision) {
        const settings = await getMulticaSettings();
        if (!current()) return;
        if (!settings.connected || settings.bindingGeneration !== bindingGeneration || !settings.workspaces.some(w => w.id === workspaceId)) return expired();
        checkedRevision.current = revision;
      }
      if (request.dispatched) {
        const summary = await getRemoteExecutionSummary(workspaceId);
        if (!current()) return;
        if (summary.bindingGeneration !== bindingGeneration || summary.workspaceId !== workspaceId || summary.runtimeId !== expectedRuntimeId) return expired();
        if (!summary.syncComplete) return waitForPending();
        const target = summary.tasks.find(task => task.id === id);
        if (!target) return waitForPending();
        if (target.workspaceId !== workspaceId || target.issueRef?.trim() !== issueId || target.status !== 'queued') return expired();
        const siblings = summary.tasks.filter(task => task.workspaceId === workspaceId && task.issueRef?.trim() === issueId);
        if (hasBlockingTask({ tasks: siblings }, true)) return expired();
        if (target.nodeDeliveryUnavailable) return fail({ key: NODE_DELIVERY_UNAVAILABLE_KEY, recheck: false });
      }
      const detail = await getRemoteTaskRequirement(id, workspaceId, bindingGeneration, issueId, expectedRuntimeId);
      if (!current()) return;
      if (detail.id !== id || detail.workspaceId !== workspaceId || detail.issueRef?.trim() !== issueId || detail.status !== 'queued') return expired();
      if (detail.nodeDeliveryUnavailable) return fail({ key: NODE_DELIVERY_UNAVAILABLE_KEY, recheck: false });
      controller.abort(); // Coalesced focus/task notifications cannot re-read a finished authoritative detail.
      onReady(detail.requirement ?? detail.title, { source: request.source, workspaceId, bindingGeneration, expectedRuntimeId,
        remoteTaskId: id, expectedIssueId: issueId, title: detail.title, attachments: detail.attachments });
    } catch (err) {
      if (current()) fail({ error: err, recheck: codeOf(err) === 'multica.network-failed' || err instanceof Error });
    }
  }, [notify => {
    refreshNow.current = notify;
    return subscribeRemoteTaskUpdates((_origin, historyWorkspace) => { if (historyWorkspace === undefined) notify(); });
  }, notify => subscribeRemoteSourceSettingsUpdates(() => { ++settingsRevision.current; notify(); })]);

  useEffect(() => {
    const controller = owner.current;
    const wake = () => refreshNow.current();
    queueMicrotask(() => { if (controller && !controller.signal.aborted) wake(); });
    document.addEventListener('visibilitychange', wake);
    window.addEventListener('focus', wake);
    return () => { document.removeEventListener('visibilitychange', wake); window.removeEventListener('focus', wake); };
  }, []);
  return <PreparationStatus onBack={onBack} onRefresh={() => refreshNow.current()} />;
}

function PreparationStatus({ problem, onBack, onRefresh }: { problem?: Problem; onBack(): void; onRefresh?: () => void }) {
  const { t } = useTranslation();
  return <div className="m-auto flex max-w-md flex-col items-center gap-3 p-5 text-center text-sm">
    {problem ? <p role="alert">{'key' in problem ? t(problem.key) : displayAppError(t, problem.error)}</p> : <div role="status" className="flex items-center gap-2"><Loader2 className="size-4 animate-spin" />{t('remote.taskManagement.preparingTask')}</div>}
    <div className="flex gap-2">
      {onRefresh && <Button size="sm" onClick={onRefresh}>{t('common.refresh')}</Button>}
      <Button size="sm" variant="outline" onClick={onBack}>{t('conversation.sidebar.remoteTaskManagement')}</Button>
    </div>
  </div>;
}
