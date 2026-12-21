/** @vitest-environment jsdom */
import { act, StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { AppProviders } from '@/components/AppProviders';
import i18n from '@/i18n';

vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));

function stubDom() {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
}

it('pushes the canonical conversation route when opening local history from the remote board', async () => {
  stubDom();
  window.history.replaceState(null, '', '/chat/remote-tasks');
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const workspace = { id: 'ws', name: 'Team', slug: 'team', provider: 'claude-acp' };
  const scope = { workspaceId: workspace.id, bindingGeneration: 0, syncComplete: true };
  vi.spyOn(browserApi, 'getRemoteIssueBoard').mockResolvedValue({
    source: 'multica', connected: true, authInvalidated: false, workspaces: [workspace], lastActiveWorkspaceId: workspace.id,
    bindingGeneration: 0, boardsByWorkspace: { [workspace.id]: { syncComplete: true, issues: [] } },
  });
  vi.spyOn(browserApi, 'getRemoteExecutionSummary').mockResolvedValue({ ...scope, tasks: [] });
  vi.spyOn(browserApi, 'getRemoteExecutionHistory').mockResolvedValue({ ...scope, tasks: [{
    id: 'saved', workspaceId: workspace.id, title: 'Saved remote session', issueRef: null, status: 'completed',
    projectId: 'default', localTaskId: 'mock-task', runId: 'run-052', kind: null, lastActivityAt: null,
  }] });
  vi.spyOn(browserApi, 'getConversationRun').mockReturnValue(new Promise(() => {}));
  try {
    await act(async () => root.render(<AppProviders><App /></AppProviders>));
    const link = [...host.querySelectorAll('button')].find(button => button.textContent?.includes('Saved remote session'))!;
    expect(link).toBeDefined();
    await act(async () => link.click());
    expect(location.pathname).toBe('/chat/projects/default/tasks/mock-task/runs/run-052');
  } finally {
    await act(async () => root.unmount());
    host.remove();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
}, 20_000);

it('offers a pre-attached connection only on an ordinary send draft', async () => {
  stubDom();
  const connection = await browserApi.createServerConnection({ name: 'Fixture', host: 'example.invalid', port: 22, username: 'demo', authMethod: 'password', env: 'test' });
  window.history.replaceState(null, '', '/chat');
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const button = (key: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t(key)}"]`);
  const offersConnection = async () => {
    await act(async () => { button('acp.addMenu')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })); });
    const menu = document.querySelector<HTMLElement>('[role="menu"]')!;
    const offered = [...menu.querySelectorAll('[role="menuitem"]')].some(el => el.textContent === i18n.t('connections.reference.attach'));
    await act(async () => { menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    return offered;
  };
  try {
    await act(async () => root.render(<StrictMode><AppProviders><App /></AppProviders></StrictMode>));
    expect(await offersConnection()).toBe(true);
    await act(async () => {
      window.history.pushState(null, '', '/chat/scheduled-tasks/new');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(host.querySelector('[data-conversation-composer="quick"]')).not.toBeNull();
    expect(await offersConnection()).toBe(false);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    await browserApi.deleteServerConnection(connection.id);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
}, 20_000);
