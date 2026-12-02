import { emitTo, listen } from '@tauri-apps/api/event';
import { invokeCommand } from '@/api/shared';
import { fileContentStore } from '@/components/workspace/files/file-content-store';
import { getOverlayPortalHost } from '@/lib/portal-container';

const FLUSH = 'workspace-window-flush';
const FLUSHED = 'workspace-window-flushed';
const RESUME = 'workspace-window-resume';
const RESPONSE_TIMEOUT_MS = 8_000;
type FlushRequest = { closeId: string; requestId: string };
type FlushResult = { requestId: string; label: string; saved: boolean };
export const workspaceCloseControlsAttribute = 'data-workspace-close-controls';

export function pauseWorkspaceInput() {
  const root = document.getElementById('root');
  const overlays = getOverlayPortalHost();
  const changed = new Set<Element>();
  const pause = (element: Element) => {
    if (element.hasAttribute('inert') || element.hasAttribute(workspaceCloseControlsAttribute)) return;
    element.setAttribute('inert', '');
    changed.add(element);
  };
  const pauseOverlays = () => { if (overlays) Array.from(overlays.children).forEach(pause); };
  if (root) pause(root);
  pauseOverlays();
  const observer = new MutationObserver(pauseOverlays);
  if (overlays) observer.observe(overlays, { childList: true });
  return () => {
    observer.disconnect();
    for (const element of changed) element.removeAttribute('inert');
  };
}

export async function registerDetachedEditorFlush(label: string, onPaused: (paused: boolean) => void = () => {}) {
  let pause: { closeId: string; resume: () => void } | null = null;
  let resumedCloseId: string | null = null;
  const target = { kind: 'Webview' as const, label };
  const resume = () => {
    pause?.resume();
    pause = null;
    onPaused(false);
  };
  const stopResume = await listen<string>(RESUME, ({ payload }) => {
    resumedCloseId = payload;
    if (pause?.closeId === payload) resume();
  }, { target });
  try {
    const stopFlush = await listen<FlushRequest>(FLUSH, async ({ payload: { closeId, requestId } }) => {
      if (closeId === resumedCloseId) return;
      if (pause && pause.closeId !== closeId) resume();
      if (!pause) {
        pause = { closeId, resume: pauseWorkspaceInput() };
        onPaused(true);
      }
      const saved = await fileContentStore.flushAll().catch(() => false);
      if (pause?.closeId === closeId) {
        await emitTo({ kind: 'Webview', label: 'main' }, FLUSHED, { requestId, label, saved });
      }
    }, { target });
    return () => { stopFlush(); stopResume(); if (pause) resume(); };
  } catch (error) {
    stopResume();
    throw error;
  }
}

interface WorkspaceFlushOptions {
  signal?: AbortSignal;
  exitRequestId?: () => Promise<string | undefined>;
}

export async function flushWorkspaceWindows(closeId: string, { signal, exitRequestId }: WorkspaceFlushOptions = {}) {
  if (signal?.aborted) return false;
  const pending = new Set<string>();
  const removed = new Set<string>();
  const requestId = crypto.randomUUID();
  let finish!: (saved: boolean) => void;
  const result = new Promise<boolean>(resolve => { finish = resolve; });
  let finishAborted!: (saved: false) => void;
  const cancelled = new Promise<false>(resolve => { finishAborted = resolve; });
  const abort = () => finishAborted(false);
  const settle = (label: string, saved: boolean) => {
    if (!pending.delete(label)) return;
    if (!saved) finish(false);
    else if (!pending.size) finish(true);
  };
  let stop: (() => void) | undefined;
  let stopOwnership: (() => void) | undefined;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  signal?.addEventListener('abort', abort, { once: true });
  try {
    stop = await listen<FlushResult>(FLUSHED, ({ payload }) => {
      if (payload.requestId === requestId) settle(payload.label, payload.saved);
    }, { target: { kind: 'Webview', label: 'main' } });
    if (signal?.aborted) return false;
    // An in-flight return can destroy its source after the registry takes the close snapshot.
    stopOwnership = await listen<string | null>('workspace-windows-changed', ({ payload: label }) => {
      if (label) {
        removed.add(label);
        settle(label, true);
      }
    });
    if (signal?.aborted) return false;
    const request = await exitRequestId?.();
    if (signal?.aborted) return false;
    const { owners } = await invokeCommand<{ owners: { label: string }[] }>('workspace_window_begin_close',
      request ? { closeId, exitRequestId: request } : { closeId });
    if (signal?.aborted) {
      // A window-only acquisition may have been dispatched before the exit was attached.
      await resumeWorkspaceWindows(closeId);
      return false;
    }
    for (const { label } of owners) {
      if (!removed.has(label)) pending.add(label);
    }
    if (!pending.size) finish(true);
    else timeout = setTimeout(() => finish(false), RESPONSE_TIMEOUT_MS);
    for (const label of pending) {
      void emitTo({ kind: 'Webview', label }, FLUSH, { closeId, requestId } satisfies FlushRequest).catch(() => {});
    }
    const saving = Promise.all([fileContentStore.flushAll(), result]).then(results => results.every(Boolean));
    return await Promise.race([saving, cancelled]);
  } finally {
    clearTimeout(timeout);
    signal?.removeEventListener('abort', abort);
    stop?.();
    stopOwnership?.();
  }
}

export function resumeWorkspaceWindows(closeId: string) {
  return invokeCommand('workspace_window_end_close', { closeId });
}
