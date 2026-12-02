import { readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { prepareWindowClose } from '@/lib/window-close-guard';

function dependencies(overrides: Partial<Parameters<typeof prepareWindowClose>[0]> = {}) {
  return {
    flushPendingChanges: vi.fn().mockResolvedValue(true),
    requestSaveFailureDecision: vi.fn().mockResolvedValue('cancel'),
    ...overrides,
  };
}

describe('window close transaction', () => {
  it('grants both permissions required by the coordinated close path', () => {
    const capability = JSON.parse(readFileSync(
      path.resolve(__dirname, '../../src-tauri/capabilities/default.json'),
      'utf8',
    )) as { permissions?: string[] };

    expect(capability.permissions).toContain('core:window:allow-close');
    expect(capability.permissions).toContain('core:window:allow-destroy');
  });

  it('allows closing after saving without asking for a decision', async () => {
    const deps = dependencies();
    await expect(prepareWindowClose(deps)).resolves.toBe(true);
    expect(deps.flushPendingChanges).toHaveBeenCalledOnce();
    expect(deps.requestSaveFailureDecision).not.toHaveBeenCalled();
  });

  it('retries saving before completing the close', async () => {
    const flush = vi.fn()
      .mockResolvedValueOnce(false)
      .mockResolvedValueOnce(true);
    const deps = dependencies({
      flushPendingChanges: flush,
      requestSaveFailureDecision: vi.fn().mockResolvedValue('retry'),
    });

    await expect(prepareWindowClose(deps)).resolves.toBe(true);
    expect(flush).toHaveBeenCalledTimes(2);
  });

  it('cancels closing without stopping sessions when saving fails', async () => {
    const deps = dependencies({
      flushPendingChanges: vi.fn().mockResolvedValue(false),
      requestSaveFailureDecision: vi.fn().mockResolvedValue('cancel'),
    });

    await expect(prepareWindowClose(deps)).resolves.toBe(false);
  });

  it('completes the close after the user discards changes', async () => {
    const deps = dependencies({
      flushPendingChanges: vi.fn().mockResolvedValue(false),
      requestSaveFailureDecision: vi.fn().mockResolvedValue('discard'),
    });

    await expect(prepareWindowClose(deps)).resolves.toBe(true);
  });

  it('treats an unexpected flush error as a save failure decision', async () => {
    const deps = dependencies({
      flushPendingChanges: vi.fn().mockRejectedValue(new Error('write failed')),
      requestSaveFailureDecision: vi.fn().mockResolvedValue('discard'),
    });

    await expect(prepareWindowClose(deps)).resolves.toBe(true);
    expect(deps.requestSaveFailureDecision).toHaveBeenCalledTimes(1);
  });

  it.each([true, false])('ignores a save result after cancellation (%s)', async (saved) => {
    const controller = new AbortController();
    let finishFlush!: (saved: boolean) => void;
    const write = new Promise<boolean>((resolve) => { finishFlush = resolve; });
    const deps = dependencies({ flushPendingChanges: () => write });
    const result = prepareWindowClose(deps, controller.signal);
    controller.abort();
    finishFlush(saved);
    await expect(result).resolves.toBe(false);
    expect(deps.requestSaveFailureDecision).not.toHaveBeenCalled();
  });
});
