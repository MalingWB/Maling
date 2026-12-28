/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import * as api from '@/api';
import * as client from '@/api/client';
import { AppProviders } from '@/components/AppProviders';
import { ReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { DemoApp } from '../../marketing/demo/DemoApp';
import { browserApi as demo } from '../../marketing/demo/runtime';

// Stop at the loaded run boundary; the ACP renderer requires real browser layout.
vi.mock('@/pages/ConversationRunPage', () => ({
  ConversationRunPage: ({ run }: { run: { runId: string } }) => <div data-opened-run={run.runId} />,
}));

it('opens a read-only inline preview and navigates from a paged task to its saved demo run', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('history dataset not part of this test')));
  vi.spyOn(client, 'getRuntimeApi').mockReturnValue(demo);
  vi.spyOn(api, 'subscribeTerminalEvents').mockResolvedValue(() => {});
  const bootstrap = await demo.getAppBootstrap();
  const history = vi.spyOn(api, 'getRemoteExecutionHistory');
  const preview = vi.spyOn(api, 'previewRemoteQueuedTask');
  const host = document.body.appendChild(document.createElement('div')), root = createRoot(host);
  window.history.replaceState(null, '', '/demo/#remote-tasks');
  try {
    await act(async () => root.render(<AppProviders><ReadOnlyExperience.Provider value><DemoApp bootstrap={bootstrap} layoutPreferences={{}} /></ReadOnlyExperience.Provider></AppProviders>));
    const button = (id: string) => document.querySelector<HTMLButtonElement>(`[data-testid="remote-${id}"]`);
    await vi.waitFor(async () => {
      await act(async () => { await vi.dynamicImportSettled(); });
      expect(button('preview-demo-refund-api')).not.toBeNull();
    }, { timeout: 10_000 });
    expect(preview).not.toHaveBeenCalled();
    expect(button('execute-demo-refund-api')?.disabled).toBe(true);
    await act(async () => button('preview-demo-refund-api')!.click());
    expect(preview).toHaveBeenCalledTimes(1);
    expect(button('queue-content')).not.toBeNull();
    expect(button('queue-unavailable')).not.toBeNull();
    expect(button('queue-execute')).toBeNull();
    await act(async () => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(button('queue-sheet')).toBeNull();
    await act(async () => button('more-groups')!.click());
    expect(history).not.toHaveBeenCalled();
    await act(async () => button('local-history')!.click());
    await act(async () => button('open-demo-structure-review')!.click());
    expect(location.hash).toBe('#demo-review?project=default&run=run-052');
    expect(host.querySelector('[data-opened-run]')?.getAttribute('data-opened-run')).toBe('run-052');
  } finally { await act(async () => root.unmount()); host.remove(); vi.restoreAllMocks(); vi.unstubAllGlobals(); }
}, 20_000);
