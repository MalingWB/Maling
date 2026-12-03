export type WindowCloseSaveFailureDecision = 'retry' | 'cancel' | 'discard';

interface WindowClosePreparation {
  flushPendingChanges(): Promise<boolean>;
  requestSaveFailureDecision(): Promise<WindowCloseSaveFailureDecision>;
}

export async function prepareWindowClose(dependencies: WindowClosePreparation, signal?: AbortSignal): Promise<boolean> {
  while (!signal?.aborted) {
    const saved = await dependencies.flushPendingChanges().catch(() => false);
    if (signal?.aborted) return false;
    if (saved) return true;

    const decision = await dependencies.requestSaveFailureDecision();
    if (decision === 'retry') continue;
    return !signal?.aborted && decision === 'discard';
  }
  return false;
}
