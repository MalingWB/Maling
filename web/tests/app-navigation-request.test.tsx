/** @vitest-environment jsdom */
import { useEffect } from 'react';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '@/App';
import { AppProviders } from '@/components/AppProviders';
import { EXTERNAL_APPS_SETTINGS_SECTION_ID } from '@/components/settings/ExternalAppsSettings';
import { openExternalAppSettings } from '@/lib/external-apps-store';
import { requestNavigation, useNavigationRequest, type NavigationRequest } from '@/lib/navigation-request';

// Keep the real App/Shell/SettingsPage. Only unrelated heavy destinations and notifications are replaced.
vi.mock('@/pages/ConversationHomePage', () => ({ ConversationHomePage: () => null }));
vi.mock('@/pages/ConversationRunPage', () => ({ ConversationRunPage: () => <div data-run-page /> }));
vi.mock('@/components/acp/ACPChatDialog', () => ({ configureAcpResourceCacheSessionCount: vi.fn() }));
vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));
vi.mock('@/lib/use-intervention-notifications', () => ({ useInterventionNotifications: vi.fn() }));
vi.mock('@/lib/use-scheduled-notifications', () => ({ useScheduledNotifications: vi.fn() }));

let scrollIntoView: ReturnType<typeof vi.fn>;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', vi.fn(() => ({ matches: false, addEventListener() {}, removeEventListener() {} })));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  scrollIntoView = vi.fn();
  Element.prototype.scrollIntoView = scrollIntoView;
  // The settings page probes system fonts through a canvas; jsdom has no 2D context.
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
});
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it('「自定义…」navigates the shell to the settings page and reveals the external-apps section', async () => {
  // `pushRoute` alone only rewrites the URL; the shell must switch module and page too.
  window.history.replaceState(null, '', '/chat');
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  await act(async () => root.render(<AppProviders><App /></AppProviders>));
  try {
    expect(document.getElementById(EXTERNAL_APPS_SETTINGS_SECTION_ID)).toBeNull();

    await act(async () => { openExternalAppSettings(); });

    // Settings is a conversation page in the conversation mode, like the sidebar's own「设置」button.
    const section = document.getElementById(EXTERNAL_APPS_SETTINGS_SECTION_ID);
    expect(section, 'the settings page must be showing the external-apps section').not.toBeNull();
    // The section itself is scrolled into view (not some other element on the page).
    expect(scrollIntoView.mock.instances.at(-1)).toBe(section);
    expect(scrollIntoView).toHaveBeenCalledWith({ block: 'start' });
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
});

it('repeated navigation requests to the same target each produce a new request', async () => {
  const observed: NavigationRequest[] = [];
  const Probe = () => {
    const request = useNavigationRequest();
    useEffect(() => { if (request) observed.push(request); }, [request]);
    return null;
  };
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  await act(async () => root.render(<Probe />));
  try {
    await act(async () => { requestNavigation({ page: 'settings' }, 'a'); });
    await act(async () => { requestNavigation({ page: 'settings' }, 'a'); });
    const applied = observed.slice(-2);
    expect(applied[1]!.id).toBe(applied[0]!.id + 1);
    expect(applied[1]).toMatchObject({ destination: { page: 'settings' }, anchor: 'a' });
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
});
