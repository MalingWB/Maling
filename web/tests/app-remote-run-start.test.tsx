/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { AppProviders } from '@/components/AppProviders';
import { useConversationComposerDraft } from '@/lib/conversation-composer-draft';
import i18n from '@/i18n';

const selected = vi.hoisted(() => ({ issueId: 'original-issue' as string | null }));

vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));
vi.mock('@/pages/RemoteTaskManagementPage', () => ({ RemoteTaskManagementPage: ({ onPrepareRemoteTask }: { onPrepareRemoteTask(): void }) => {
  const draft = useConversationComposerDraft();
  return <button data-prefill onClick={() => {
    draft.prefill('Remote requirement', { source: 'multica', bindingGeneration: 17, remoteTaskId: 'remote', expectedIssueId: selected.issueId, workspaceId: 'board', title: 'Remote', attachments: [] });
    onPrepareRemoteTask();
  }}>Prepare</button>;
} }));

it('returns only the launched run locator at the remote execution boundary', async () => {
  const result = await browserApi.startRemoteConversationRun({ projectId: 'remote-test', content: 'Launch', runMode: 'direct' }, 'remote', 'board', [], 17, 'original-issue');
  expect(result.status).toBe('confirmed');
  expect(Object.keys(result.locator!).sort()).toEqual(['projectId', 'runId', 'taskId', 'taskUuid']);
});

it('offers a pre-attached connection only on an ordinary send draft', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  const connection = await browserApi.createServerConnection({ name: 'Fixture', host: 'example.invalid', port: 22, username: 'demo', authMethod: 'password', env: 'test' });
  window.history.replaceState(null, '', '/chat/remote-tasks');
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const button = (key: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t(key)}"]`);
  try {
    await act(async () => root.render(<AppProviders><App /></AppProviders>));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-prefill]')!.click());
    const unbind = button('conversation.composer.removeRemoteBinding');
    expect(unbind).not.toBeNull();
    expect(button('connections.reference.attach')).toBeNull();
    await act(async () => unbind!.click());
    expect(button('connections.reference.attach')).not.toBeNull();
    await act(async () => {
      window.history.pushState(null, '', '/chat/scheduled-tasks/new');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(host.querySelector('[data-conversation-composer="quick"]')).not.toBeNull();
    expect(button('connections.reference.attach')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    host.remove();
    await browserApi.deleteServerConnection(connection.id);
    vi.unstubAllGlobals();
  }
}, 20_000);

it.each(['confirmed', 'unknown', 'unknown-after-rebind'] as const)('consumes the remote draft without resending when the start outcome is %s', async outcome => {
  selected.issueId = outcome === 'unknown-after-rebind' ? null : 'original-issue';
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.spyOn(browserApi, 'getConversationRunMode').mockResolvedValue({ mode: 'direct', directConfig: { agentType: 'claude-acp' } });
  const started = vi.spyOn(browserApi, 'startRemoteConversationRun').mockImplementation(async input => {
    const locator = { projectId: input.projectId, taskId: 'launched', taskUuid: 'task-uuid', runId: 'run-001' };
    return outcome === 'confirmed' ? { status: 'confirmed', locator } : { status: 'unknown', locator: outcome === 'unknown' ? locator : null };
  });
  const create = vi.spyOn(browserApi, 'createConversationRun');
  const snapshot = await browserApi.getConversationRun('default', 'mock-task', 'run-052');
  const read = vi.spyOn(browserApi, 'getConversationRun')
    .mockRejectedValueOnce(new Error('projection unavailable'))
    .mockResolvedValue({ ...snapshot, projectId: 'default', taskId: 'launched', taskUuid: 'task-uuid', runId: 'run-001' });
  window.history.replaceState(null, '', '/chat/remote-tasks');
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    await act(async () => root.render(<AppProviders><App /></AppProviders>));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-prefill]')!.click());
    const composer = () => host.querySelector<HTMLElement>('[data-conversation-composer="quick"]')!;
    expect(composer().querySelector('textarea')?.value).toBe('Remote requirement');
    const send = Array.from(composer().querySelectorAll('button')).find(b => b.textContent === i18n.t('acp.send'))!;
    expect(send.disabled).toBe(false);
    const sourcePath = location.pathname;
    await act(async () => send.click());
    expect(started).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ projectId: 'default' }), 'remote', 'board', [], 17, selected.issueId);
    if (outcome !== 'confirmed') {
      const notice = document.querySelector('[role="alertdialog"]');
      expect(notice?.textContent).toContain(i18n.t('conversation.composer.startUnconfirmed', { page: i18n.t('conversation.sidebar.remoteTaskManagement') }));
      const close = Array.from(notice!.querySelectorAll('button')).find(b => b.textContent === i18n.t('common.close'))!;
      await act(async () => close.click());
    }
    if (outcome !== 'unknown-after-rebind') {
      expect(location.pathname).toBe('/chat/projects/default/tasks/launched/runs/run-001');
      expect(read).toHaveBeenCalledWith('default', 'launched', 'run-001', null);
      const retry = Array.from(host.querySelectorAll('button')).find(b => b.textContent === i18n.t('common.retry'));
      expect(retry, 'retry the failed detail read in the target page').toBeDefined();
      expect(read).toHaveBeenCalledTimes(1);
      await act(async () => retry!.click());
      expect(read).toHaveBeenCalledTimes(2);
      expect(read).toHaveBeenLastCalledWith('default', 'launched', 'run-001', null);
      expect(host.contains(retry!)).toBe(false);
    } else {
      expect(read).not.toHaveBeenCalled();
      expect(location.pathname).toBe(sourcePath);
    }
    await act(async () => {
      window.history.pushState(null, '', '/chat');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(composer().querySelector('textarea')?.value).toBe('');
    expect(composer().querySelector(`[aria-label="${i18n.t('conversation.composer.removeRemoteBinding')}"]`)).toBeNull();
    const emptySend = Array.from(composer().querySelectorAll('button')).find(b => b.textContent === i18n.t('acp.send'))!;
    await act(async () => emptySend.click());
    expect(started).toHaveBeenCalledTimes(1);
    expect(create).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount()); host.remove(); vi.restoreAllMocks(); vi.unstubAllGlobals();
  }
}, 20_000);
