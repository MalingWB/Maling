import { afterEach, describe, expect, it, vi } from 'vitest';

type Handler = (event: { payload: unknown }) => void | Promise<void>;

const bus = vi.hoisted(() => ({
  global: new Map<string, Handler>(),
  scoped: new Map<string, Handler>(),
  owner: 'workspace-panel-old',
  deliver: vi.fn(async (_label: string, _event: string, _payload: unknown) => {}),
}));

vi.mock('@tauri-apps/api/event', () => ({
  emit: async (event: string) => { await bus.global.get(event)?.({ payload: null }); },
  listen: async (event: string, handler: Handler) => {
    bus.global.set(event, handler);
    return () => bus.global.delete(event);
  },
  emitTo: ({ label }: { label: string }, event: string, payload: unknown) => bus.deliver(label, event, payload),
}));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({
    label: 'workspace-panel-file',
    listen: async (event: string, handler: Handler) => {
      bus.scoped.set(event, handler);
      return () => bus.scoped.delete(event);
    },
  }),
}));
vi.mock('@/lib/workspace-detached', () => ({
  refreshWorkspaceOwners: async () => {},
  workspaceWindowOwner: () => bus.owner,
  workspaceWindowOwns: () => false,
}));

import { announceBrowserTargetOwner, sendBrowserTarget } from '@/components/workspace/browser/browser-target-relay';
import { browserResource } from '@/components/workspace/browser/browser-surface';

afterEach(() => {
  bus.global.clear();
  bus.scoped.clear();
  bus.deliver.mockReset();
});

describe('cross-window browser links', () => {
  it('delivers a pending file-window link to the restored owner on its readiness signal', async () => {
    let ready = false;
    bus.deliver.mockImplementation(async (label, event, payload) => {
      if (!ready || label !== 'main' || event !== 'workspace-browser-open') return;
      const request = payload as { id: string; url: string };
      expect(request.url).toBe('https://example.com/guide');
      await bus.scoped.get('workspace-browser-opened')?.({
        payload: { id: request.id, target: { pageId: 'restored-page', label } },
      });
    });
    const opened = sendBrowserTarget(browserResource('Browser'), 'https://example.com/guide');
    await vi.waitFor(() => expect(bus.deliver).toHaveBeenCalledTimes(2));
    ready = true;
    // The detached owner still appears in the registry until main acknowledges the return.
    await announceBrowserTargetOwner();
    await expect(opened).resolves.toEqual({ pageId: 'restored-page', label: 'main' });
    expect(bus.scoped.size).toBe(0);
    expect(bus.global.size).toBe(0);
  });
});
