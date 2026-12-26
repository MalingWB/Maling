import { useCallback, useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useTranslation } from 'react-i18next';
import { getCurrentWindow } from '@tauri-apps/api/window';
import {
  completeMainWindowClose,
  resolveAppExit,
  subscribeAppExitCancelled,
  subscribeAppExitRequested,
  updateAppExitPreparation,
} from '@/api';
import { isTauriRuntime } from '@/api/shared';
import type { DesktopPlatform, UpdateAppExitPreparationInput } from '@/types';
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { flushWorkspaceWindows, pauseWorkspaceInput, resumeWorkspaceWindows, workspaceCloseControlsAttribute } from '@/lib/workspace-window-close';
import { getOverlayPortalHost } from '@/lib/portal-container';
import {
  prepareWindowClose,
  type WindowCloseSaveFailureDecision,
} from '@/lib/window-close-guard';

interface WindowCloseSaveFailureDialogProps {
  open: boolean;
  action: 'close' | 'exit';
  onOpenChange(open: boolean): void;
  onDecision(decision: WindowCloseSaveFailureDecision): void;
}

export function WindowCloseSaveFailureDialog({
  open,
  action,
  onOpenChange,
  onDecision,
}: WindowCloseSaveFailureDialogProps) {
  const { t } = useTranslation();

  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      <AlertDialogContent {...{ [workspaceCloseControlsAttribute]: '' }}>
        <AlertDialogHeader>
          <AlertDialogTitle>{t('common.windowCloseSaveFailedTitle')}</AlertDialogTitle>
          <AlertDialogDescription>
            {t(action === 'close' ? 'common.windowCloseSaveFailedDescriptionClose' : 'common.windowCloseSaveFailedDescription')}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogAction variant="outline" onClick={() => onDecision('retry')}>
            {t('common.retrySave')}
          </AlertDialogAction>
          <AlertDialogCancel onClick={() => onDecision('cancel')}>
            {t('common.cancelClose')}
          </AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => onDecision('discard')}>
            {t(action === 'close' ? 'common.discardChangesAndClose' : 'common.discardChangesAndExit')}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

export function WorkspaceWindowCloseProgress() {
  const { t } = useTranslation();
  return createPortal(
    <div role="status" {...{ [workspaceCloseControlsAttribute]: '' }} className="fixed bottom-3 right-3 z-50 rounded border bg-background px-3 py-2 text-sm text-foreground">
      {t('workspace.filesPanel.saving')}
    </div>,
    getOverlayPortalHost() ?? document.body,
  );
}

type PreparationPhase = UpdateAppExitPreparationInput['phase'];

interface ActiveWindowClose {
  id: string;
  phase: PreparationPhase | 'finishing';
  cancellation: AbortController;
  exit?: { requestId: string; preparation?: { phase: PreparationPhase; pending: Promise<void> } };
  done: Promise<void>;
}

export function WindowCloseCoordinator({ platform }: { platform?: DesktopPlatform | null }) {
  const [saveFailureDialogOpen, setSaveFailureDialogOpen] = useState(false);
  const [pendingAction, setPendingAction] = useState<'close' | 'exit'>('exit');
  const [inputPaused, setInputPaused] = useState(false);
  const decisionResolverRef = useRef<((decision: WindowCloseSaveFailureDecision) => void) | null>(null);

  const resolveSaveFailureDecision = useCallback((decision: WindowCloseSaveFailureDecision) => {
    const resolve = decisionResolverRef.current;
    decisionResolverRef.current = null;
    setSaveFailureDialogOpen(false);
    resolve?.(decision);
  }, []);

  const requestSaveFailureDecision = useCallback(() => new Promise<WindowCloseSaveFailureDecision>((resolve) => {
    decisionResolverRef.current = resolve;
    setSaveFailureDialogOpen(true);
  }), []);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    const appWindow = getCurrentWindow();
    let disposed = false;
    const unlisten: (() => void)[] = [];
    let active: ActiveWindowClose | null = null;
    let lastCancelledRequestId: string | undefined;
    let exiting = false;

    const cancel = (close: ActiveWindowClose) => {
      close.cancellation.abort();
      if (!disposed) resolveSaveFailureDecision('cancel');
    };

    const updatePreparation = (close: ActiveWindowClose, phase: PreparationPhase) => {
      close.phase = phase;
      const { exit, cancellation: { signal } } = close;
      if (!exit || exit.preparation?.phase === phase) return exit?.preparation?.pending;
      const send = async () => {
        signal.throwIfAborted();
        await updateAppExitPreparation({ requestId: exit.requestId, closeId: close.id, phase });
      };
      const pending = exit.preparation ? exit.preparation.pending.then(send) : send();
      exit.preparation = { phase, pending };
      void pending.catch(() => {
        if (signal.aborted) return;
        cancel(close);
        void resolveAppExit({ requestId: exit.requestId, decision: 'cancel' }).catch(() => {});
      });
      return pending;
    };

    const runClose = async (close: ActiveWindowClose) => {
      const { signal } = close.cancellation;
      let resumeInput: (() => void) | undefined;
      const interrupted = new Promise<false>((resolve) => {
        if (signal.aborted) resolve(false);
        else signal.addEventListener('abort', () => resolve(false), { once: true });
      });
      const prepare = async () => {
        await close.exit?.preparation?.pending;
        if (signal.aborted) return false;
        resumeInput = pauseWorkspaceInput();
        setInputPaused(true);
        return prepareWindowClose({
          async flushPendingChanges() {
            await updatePreparation(close, 'saving');
            return flushWorkspaceWindows(close.id, {
              signal,
              async exitRequestId() {
                const exit = close.exit;
                await exit?.preparation?.pending;
                return exit?.requestId;
              },
            });
          },
          async requestSaveFailureDecision() {
            await updatePreparation(close, 'awaiting-decision');
            return signal.aborted ? 'cancel' : requestSaveFailureDecision();
          },
        }, signal);
      };
      try {
        const proceed = await Promise.race([prepare(), interrupted]);
        if (signal.aborted) return;
        close.phase = 'finishing';
        const preparation = close.exit?.preparation;
        if (preparation) await Promise.race([preparation.pending, interrupted]);
        if (signal.aborted) return;
        if (close.exit) {
          const decision = resolveAppExit({ requestId: close.exit.requestId, decision: proceed ? 'proceed' : 'cancel' });
          const accepted = await Promise.race([decision.then(() => true), interrupted]);
          exiting = proceed && accepted;
        } else if (proceed) {
          exiting = (await completeMainWindowClose()) === 'app-exiting';
        }
      } catch {
        if (close.exit && !signal.aborted) {
          void resolveAppExit({ requestId: close.exit.requestId, decision: 'cancel' }).catch(() => {});
        }
      } finally {
        close.phase = 'finishing';
        close.cancellation.abort();
        if (!exiting && resumeInput) {
          await resumeWorkspaceWindows(close.id).catch(() => {});
          resumeInput();
          if (!disposed) setInputPaused(false);
        }
        active = null;
      }
    };

    const startClose = (requestId?: string): Promise<void> => {
      if (disposed || exiting) return Promise.resolve();
      if (requestId && requestId === lastCancelledRequestId) return Promise.resolve();
      if (requestId && active?.exit?.requestId === requestId) return active.done;
      if (requestId && active && (active.phase === 'finishing' || active.exit)) {
        return active.done.then(() => startClose(requestId));
      }
      if (!active) {
        const close: ActiveWindowClose = {
          id: crypto.randomUUID(), phase: 'saving', cancellation: new AbortController(),
          done: Promise.resolve().then(() => runClose(close)),
        };
        active = close;
        setPendingAction('close');
      }
      if (requestId && active.phase !== 'finishing') {
        active.exit = { requestId };
        setPendingAction('exit');
        void updatePreparation(active, active.phase);
      }
      return active.done;
    };

    const track = (stop: () => void) => {
      if (disposed) stop();
      else unlisten.push(stop);
    };
    void appWindow.onCloseRequested((event) => {
      event.preventDefault();
      return startClose();
    }).then(track);
    void subscribeAppExitCancelled(({ requestId }) => {
      lastCancelledRequestId = requestId;
      if (active?.exit?.requestId === requestId) cancel(active);
    }).then(async (stop) => {
      track(stop);
      if (!disposed) track(await subscribeAppExitRequested(({ requestId }) => startClose(requestId)));
    });
    return () => {
      disposed = true;
      for (const stop of unlisten) stop();
      if (active) {
        cancel(active);
        if (active.exit) void resolveAppExit({ requestId: active.exit.requestId, decision: 'cancel' }).catch(() => {});
      }
      decisionResolverRef.current?.('cancel');
      decisionResolverRef.current = null;
    };
  }, [requestSaveFailureDecision, resolveSaveFailureDecision]);

  return <>
    {inputPaused && !saveFailureDialogOpen && <WorkspaceWindowCloseProgress />}
    <WindowCloseSaveFailureDialog
      open={saveFailureDialogOpen}
      action={pendingAction === 'close' && platform === 'macos' ? 'close' : 'exit'}
      onOpenChange={(open) => {
        if (!open) resolveSaveFailureDecision('cancel');
      }}
      onDecision={resolveSaveFailureDecision}
    />
  </>;
}
