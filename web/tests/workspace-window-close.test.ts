// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { flushWorkspaceWindows, registerDetachedEditorFlush } from '@/lib/workspace-window-close';

const api = vi.hoisted(() => ({ listen: vi.fn(), emitTo: vi.fn(), invokeCommand: vi.fn(), flushAll: vi.fn() }));
vi.mock('@/api/shared', () => ({ invokeCommand: api.invokeCommand }));
vi.mock('@tauri-apps/api/event', () => ({ listen: api.listen, emitTo: api.emitTo }));
vi.mock('@/components/workspace/files/file-content-store', () => ({ fileContentStore: { flushAll: api.flushAll } }));

beforeEach(() => {
  vi.resetAllMocks();
  api.flushAll.mockResolvedValue(true);
  api.invokeCommand.mockResolvedValue({ owners: [{ label: 'a' }, { label: 'b' }] });
  api.emitTo.mockResolvedValue(undefined);
});
afterEach(() => { vi.useRealTimers(); });

it('pauses detached input before saving and keeps it paused after acknowledging', async () => {
  const root = document.createElement('div');
  root.id = 'root';
  document.body.append(root);
  api.listen.mockResolvedValue(() => {});
  let pausedDuringSave = false;
  api.flushAll.mockImplementation(async () => {
    pausedDuringSave = root.hasAttribute('inert');
    return true;
  });
  const dispose = await registerDetachedEditorFlush('editor');
  try {
    const flush = api.listen.mock.calls.find(([event]) => event === 'workspace-window-flush')![1];
    await flush({ payload: { closeId: 'close-1', requestId: 'attempt-1' } });
    expect(pausedDuringSave).toBe(true);
    expect(root.hasAttribute('inert')).toBe(true);
    const resume = api.listen.mock.calls.find(([event]) => event === 'workspace-window-resume')![1];
    resume({ payload: 'other-close' });
    expect(root.hasAttribute('inert')).toBe(true);
    resume({ payload: 'close-1' });
    expect(root.hasAttribute('inert')).toBe(false);
  } finally {
    dispose();
    root.remove();
  }
});

it('requires acknowledgements from every owner in the same close transaction', async () => {
  let receive!: (event: {payload: {requestId: string; label: string; saved: boolean}}) => void;
  const stop = vi.fn();
  api.listen.mockImplementation(async (event, fn) => {
    if (event === 'workspace-window-flushed') receive = fn;
    return stop;
  });
  const finished = vi.fn();
  const result = flushWorkspaceWindows('close-1').then(finished);
  await vi.waitFor(() => expect(api.emitTo).toHaveBeenCalledTimes(2));
  expect(api.invokeCommand).toHaveBeenCalledWith('workspace_window_begin_close', { closeId: 'close-1' });
  const id = api.emitTo.mock.calls[0][2].requestId;
  const ack = (label: string, requestId = id) => receive({ payload: { label, requestId, saved: true } });
  ack('b', 'stale');
  ack('unknown');
  ack('a');
  ack('a');
  await Promise.resolve();
  expect(finished).not.toHaveBeenCalled();
  ack('b');
  await result;
  expect(finished).toHaveBeenCalledWith(true);
  expect(stop).toHaveBeenCalledTimes(2);
});

it('keeps the close decision pending on an unavailable editor, then reports a save failure', async () => {
  vi.useFakeTimers();
  const stop = vi.fn();
  api.listen.mockResolvedValue(stop);
  const result = flushWorkspaceWindows('close-1');
  await vi.advanceTimersByTimeAsync(10_000);
  await expect(result).resolves.toBe(false);
  expect(stop).toHaveBeenCalledTimes(2);
});

it('settles a returning window that is destroyed after the close snapshot', async () => {
  const listeners = new Map<string, (event: { payload?: unknown }) => void>();
  api.listen.mockImplementation(async (event, receive) => {
    listeners.set(event, receive);
    return () => { listeners.delete(event); };
  });
  const attached = { revision: 1, owners: [{ key: 'editor', label: 'a' }] };
  api.invokeCommand.mockResolvedValue(attached);
  const result = flushWorkspaceWindows('close-with-return');
  await vi.waitFor(() => expect(api.emitTo).toHaveBeenCalledTimes(1));
  listeners.get('workspace-windows-changed')?.({ payload: 'a' });
  await expect(result).resolves.toBe(true);
}, 1_500);

it('returns a detached save conflict to the requesting main window', async () => {
  api.flushAll.mockResolvedValue(false);
  api.listen.mockResolvedValue(() => {});
  const dispose = await registerDetachedEditorFlush('editor');
  try {
    const flush = api.listen.mock.calls.find(([event]) => event === 'workspace-window-flush')![1];
    await flush({ payload: { closeId: 'close-1', requestId: 'request-1' } });
    expect(api.emitTo).toHaveBeenCalledWith({ kind: 'Webview', label: 'main' }, 'workspace-window-flushed',
      { requestId: 'request-1', label: 'editor', saved: false });
  } finally {
    dispose();
  }
});

it('drops only the wait and its listeners when the exit expires during a local write', async () => {
  const controller = new AbortController();
  const stop = vi.fn();
  api.listen.mockResolvedValue(stop);
  let finishWrite!: (saved: boolean) => void;
  api.flushAll.mockReturnValue(new Promise((resolve) => { finishWrite = resolve; }));
  const saving = flushWorkspaceWindows('close-1', { signal: controller.signal, exitRequestId: async () => 'exit-1' });
  await vi.waitFor(() => expect(api.flushAll).toHaveBeenCalledOnce());
  expect(api.invokeCommand).toHaveBeenCalledExactlyOnceWith('workspace_window_begin_close', { closeId: 'close-1', exitRequestId: 'exit-1' });
  controller.abort();
  await expect(saving).resolves.toBe(false);
  expect(stop).toHaveBeenCalledTimes(2);
  finishWrite(true);
});
