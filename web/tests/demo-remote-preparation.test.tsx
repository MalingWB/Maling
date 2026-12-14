/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import * as api from '@/api';
import * as client from '@/api/client';
import { AppProviders } from '@/components/AppProviders';
import { ReadOnlyExperience } from '@/components/ReadOnlyExperience';
import i18n from '@/i18n';
import { DemoApp } from '../../marketing/demo/DemoApp';
import { browserApi as demo } from '../../marketing/demo/runtime';

it('previews the original queued fixture from the actual DemoApp board without dispatch or start', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('history dataset not part of this test')));
  vi.spyOn(client, 'getRuntimeApi').mockReturnValue(demo);
  vi.spyOn(api, 'subscribeTerminalEvents').mockResolvedValue(() => {});
  const dispatch = vi.spyOn(api, 'rerunRemoteIssue'), start = vi.spyOn(api, 'startRemoteConversationRun');
  const bootstrap = await demo.getAppBootstrap();
  const summary = await demo.getRemoteExecutionSummary('demo-team');
  const original = summary.tasks.find(task => task.status === 'queued')!;
  const host = document.body.appendChild(document.createElement('div')), root = createRoot(host);
  window.history.replaceState(null, '', '/demo/#remote-tasks');
  try {
    await act(async () => root.render(<AppProviders><ReadOnlyExperience.Provider value><DemoApp bootstrap={bootstrap} layoutPreferences={{}} /></ReadOnlyExperience.Provider></AppProviders>));
    const execute = () => host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('conversation.sidebar.remoteTasks.executeTask')}"]`);
    await vi.waitFor(async () => { await act(async () => { await vi.dynamicImportSettled(); }); expect(execute()).not.toBeNull(); });
    await act(async () => execute()!.click());
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(host.querySelector('textarea')?.value).toBe(original.title);
    const send = [...host.querySelectorAll('button')].find(b => b.textContent === i18n.t('acp.send'));
    expect(send?.disabled).toBe(true);
    expect(dispatch).not.toHaveBeenCalled(); expect(start).not.toHaveBeenCalled();
  } finally { await act(async () => root.unmount()); host.remove(); vi.restoreAllMocks(); vi.unstubAllGlobals(); }
}, 20_000);
