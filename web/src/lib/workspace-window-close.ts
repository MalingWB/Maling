import { emitTo, listen } from '@tauri-apps/api/event';
import { invokeCommand } from '@/api/shared';
import { fileContentStore } from '@/components/workspace/files/file-content-store';

const FLUSH = 'workspace-window-flush';
const FLUSHED = 'workspace-window-flushed';
const RESPONSE_TIMEOUT_MS = 8_000;
type FlushResult = { requestId: string; label: string; saved: boolean };

export async function registerDetachedEditorFlush(label: string) {
  return listen<string>(FLUSH, async ({ payload: requestId }) => {
    const saved = await fileContentStore.flushAll().catch(() => false);
    await emitTo({ kind: 'Webview', label: 'main' }, FLUSHED, { requestId, label, saved });
  }, { target: { kind: 'Webview', label } });
}

async function flushDetachedEditors() {
  const { owners } = await invokeCommand<{ owners: { label: string }[] }>('workspace_window_owners');
  const pending = new Set(owners.map(owner => owner.label));
  if (!pending.size) return true;

  const requestId = crypto.randomUUID();
  let finish!: (saved: boolean) => void;
  const result = new Promise<boolean>(resolve => { finish = resolve; });
  const stop = await listen<FlushResult>(FLUSHED, ({ payload }) => {
    if (payload.requestId !== requestId || !pending.delete(payload.label)) return;
    if (!payload.saved) finish(false);
    else if (!pending.size) finish(true);
  }, { target: { kind: 'Webview', label: 'main' } });
  const timeout = setTimeout(() => finish(false), RESPONSE_TIMEOUT_MS);
  try {
    for (const label of pending) {
      void emitTo({ kind: 'Webview', label }, FLUSH, requestId).catch(() => finish(false));
    }
    return await result;
  } finally {
    clearTimeout(timeout);
    stop();
  }
}

export async function flushWorkspaceWindows() {
  const results = await Promise.all([fileContentStore.flushAll(), flushDetachedEditors()]);
  return results.every(Boolean);
}
