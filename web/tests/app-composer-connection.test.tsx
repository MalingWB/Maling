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
  const scope = { workspaceId: workspace.id, bindingGeneration: 0 };
  vi.spyOn(browserApi, 'getMulticaSettings').mockResolvedValue({
    ...await browserApi.getMulticaSettings(), enabled: true, connected: true, patSet: true, daemonIdSet: true,
    workspaces: [workspace], activeWorkspaceId: workspace.id,
  });
  vi.spyOn(browserApi, 'getRemoteTaskBoard').mockResolvedValue({
    ...scope, runtimeId: 'runtime', registrationId: 'reg', nextCursor: null, groups: [{
      issueId: 'issue', issueKey: 'GB-1', issueTitle: 'Reconcile', issueStatus: 'done', projectName: null, nextCursor: null,
      projectId: null, autoExecutable: false,
      tasks: [{ remoteTaskId: 'saved', autoExecute: null, nodeName: 'Review', round: 1, agentName: 'Reviewer', status: 'completed' }],
    }],
  });
  vi.spyOn(browserApi, 'getRemoteTaskOptions').mockResolvedValue({ ...scope, registrationId: 'reg', projectId: null, items: [], nextCursor: null });
  vi.spyOn(browserApi, 'listLocalPendingSubmissions').mockImplementation(async query => ({
    ...scope, runtimeId: 'runtime', registrationId: 'reg', category: query.category, items: [], nextCursor: null,
  }));
  vi.spyOn(browserApi, 'getRemoteExecutionSummary').mockResolvedValue({ ...scope, syncComplete: true, tasks: [] });
  vi.spyOn(browserApi, 'getRemoteExecutionHistory').mockResolvedValue({ ...scope, syncComplete: true, tasks: [{
    id: 'saved', workspaceId: workspace.id, title: 'Saved remote session', issueRef: 'issue', status: 'completed',
    projectId: 'default', localTaskId: 'mock-task', runId: 'run-052', kind: null, lastActivityAt: null,
  }] });
  vi.spyOn(browserApi, 'getConversationRun').mockReturnValue(new Promise(() => {}));
  try {
    await act(async () => root.render(<AppProviders><App /></AppProviders>));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-testid="remote-local-history"]')!.click());
    const link = host.querySelector<HTMLButtonElement>('[data-testid="remote-open-saved"]');
    expect(link).not.toBeNull();
    await act(async () => link!.click());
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
