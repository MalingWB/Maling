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

it('requires acknowledgements from every owner in the same close transaction', async () => {
  let receive!: (event: {payload: {requestId: string; label: string; saved: boolean}}) => void;
  const stop = vi.fn();
  api.listen.mockImplementation(async (_, fn) => { receive = fn; return stop; });
  const finished = vi.fn();
  const result = flushWorkspaceWindows().then(finished);
  await vi.waitFor(() => expect(api.emitTo).toHaveBeenCalledTimes(2));
  const id = api.emitTo.mock.calls[0][2];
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
  expect(stop).toHaveBeenCalledOnce();
});

it('keeps the close decision pending on an unavailable editor, then reports a save failure', async () => {
  vi.useFakeTimers();
  const stop = vi.fn();
  api.listen.mockResolvedValue(stop);
  const result = flushWorkspaceWindows();
  await vi.advanceTimersByTimeAsync(10_000);
  await expect(result).resolves.toBe(false);
  expect(stop).toHaveBeenCalledOnce();
});

it('returns a detached save conflict to the requesting main window', async () => {
  api.flushAll.mockResolvedValue(false);
  await registerDetachedEditorFlush('editor');
  await api.listen.mock.calls[0][1]({ payload: 'request-1' });
  expect(api.emitTo).toHaveBeenCalledWith({ kind: 'Webview', label: 'main' }, 'workspace-window-flushed',
    { requestId: 'request-1', label: 'editor', saved: false });
});
