/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '@/App';
import { AppProviders } from '@/components/AppProviders';
import { browserApi } from '@/api/browser';
import i18n from '@/i18n';
import type { RemoteConversationStartVm, RemoteTaskVm } from '@/types';

vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));
vi.setConfig({ testTimeout: 20_000 });
let host: HTMLElement;
let root: ReturnType<typeof createRoot>;
const boardPath = '/chat/remote-tasks';
const task = (id: string): RemoteTaskVm => ({ id, issueRef: 'issue-A', status: 'queued', workspaceId: 'board', title: id, requirement: `Requirement ${id}`, lastActivityAt: null, localTaskId: null, runId: null, projectId: null, kind: null, readiness: false, attachments: [], dpmsLinkPending: false });
const summary = (id: string) => ({ bindingGeneration: 17, runtimeId: 'runtime-A', workspaceId: 'board', syncComplete: true, tasks: [task(id)] });
function deferred<T>() {
  let resolve!: (v: T) => void, reject!: (e: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const navigate = (path: string) => act(async () => { window.history.pushState({}, '', path); window.dispatchEvent(new PopStateEvent('popstate')); });
const click = (node: HTMLElement) => act(async () => node.click());
const byKey = (key: string) => [...host.querySelectorAll('button')].find(b => b.textContent === i18n.t(key) || b.getAttribute('aria-label') === i18n.t(key))!;
const prepare = () => click(byKey('conversation.sidebar.remoteTasks.executeTask'));
const text = () => host.querySelector('textarea')?.value;
async function type(value: string) {
  const input = host.querySelector('textarea')!;
  await act(async () => { Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, value); input.dispatchEvent(new Event('input', { bubbles: true })); });
}
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', { configurable: true, value: vi.fn() });
});
afterEach(async () => { await act(async () => root?.unmount()); host?.remove(); vi.restoreAllMocks(); vi.unstubAllGlobals(); Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView'); window.localStorage.clear(); });
async function mount(path: string, workflowTemplateId?: string) {
  const ws = { id: 'board', slug: 'board', name: 'Board', provider: 'claude-acp' };
  vi.spyOn(browserApi, 'getRemoteIssueBoard').mockResolvedValue({ source: 'multica', bindingGeneration: 17, connected: true, authInvalidated: false, workspaces: [ws], lastActiveWorkspaceId: 'board', boardsByWorkspace: { board: { syncComplete: true, issues: [{ issueId: 'issue-A', issueKey: 'EX-1', title: 'Issue A', status: 'todo', statusCategory: 'todo', assigneeType: 'agent', assigneeName: null, statusName: null, position: 0, updatedAt: '2026-12-09T00:00:00Z', kind: null }] } } });
  const snapshot = vi.spyOn(browserApi, 'getRemoteExecutionSummary').mockResolvedValue(summary('T1'));
  vi.spyOn(browserApi, 'getRemoteExecutionHistory').mockResolvedValue({ ...summary('T1'), tasks: [] });
  const detail = vi.spyOn(browserApi, 'getRemoteTaskRequirement').mockImplementation(async id => task(id));
  vi.spyOn(browserApi, 'getConversationRunMode').mockResolvedValue(workflowTemplateId ? { mode: 'workflow', workflowTemplateId } : { mode: 'direct', directConfig: { agentType: 'claude-acp' } });
  const workspaces = ['A','B'].map(projectId => ({ projectId, name: projectId, workspacePath: `D:/${projectId}` }));
  vi.spyOn(browserApi, 'getConversationSidebarBootstrap').mockResolvedValue({ workspaces, pinRefs: [], lastActiveWorkspaceId: 'A', preferences: {} });
  vi.spyOn(browserApi, 'getConversationWorkspaces').mockResolvedValue(workspaces);
  window.history.replaceState(null, '', path);
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () => root.render(<AppProviders><App /></AppProviders>));
  return { detail, snapshot };
}
it('preserves the ordinary draft workspace when a pending preparation is canceled', async () => {
  const { detail } = await mount('/chat');
  await click(host.querySelector<HTMLElement>('[data-context-control="workspace"]')!);
  await click([...document.querySelectorAll<HTMLElement>('[role="option"]')].find(e => e.textContent === 'B')!);
  await type('Local B');
  await navigate(boardPath);
  detail.mockReturnValue(deferred<RemoteTaskVm>().promise);
  await prepare();
  await click(byKey('conversation.sidebar.remoteTaskManagement'));
  await navigate('/chat');
  expect(text()).toBe('Local B');
  expect(host.querySelector('[data-conversation-workspace-value]')?.textContent).toBe('B');
});
it.each(['confirmed','unknown','failed'] as const)('settles a late %s only against T1 while preserving T2 and its route', async outcome => {
  const { snapshot } = await mount(boardPath);
  const receipt = deferred<RemoteConversationStartVm>();
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun').mockReturnValueOnce(receipt.promise);
  await prepare();
  expect(text()).toBe('Requirement T1');
  await click(byKey('acp.send'));
  expect(start).toHaveBeenCalledOnce();
  snapshot.mockResolvedValue(summary('T2'));
  await navigate(boardPath); await prepare();
  expect(text()).toBe('Requirement T2');
  await act(async () => outcome === 'failed' ? receipt.reject({ code: 'run.git-not-installed', params: {} }) : receipt.resolve(outcome === 'unknown' ? { status: 'unknown', locator: null } : { status: 'confirmed', locator: { projectId: 'A', taskId: 'launched-T1', taskUuid: 'uuid', runId: 'run-001' } }));
  expect(location.pathname).toBe('/chat');
  expect(text()).toBe('Requirement T2');
  expect(document.querySelector('[role="alertdialog"]')).toBeNull();
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(start.mock.calls[0].slice(1)).toEqual(['T1','board',[],17,'issue-A','runtime-A']);
  expect(start).toHaveBeenCalledOnce();
});
it.each(['confirmed', 'failed'] as const)('settles a %s T1 behind a pending T2 preparation, even if T2 is canceled', async outcome => {
  const { detail, snapshot } = await mount(boardPath);
  const receipt = deferred<RemoteConversationStartVm>();
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun').mockReturnValueOnce(receipt.promise);
  await prepare(); await click(byKey('acp.send'));
  expect(start).toHaveBeenCalledOnce();
  snapshot.mockResolvedValue(summary('T2')); detail.mockReturnValue(deferred<RemoteTaskVm>().promise);
  await navigate(boardPath); await prepare();
  await act(async () => outcome === 'failed'
    ? receipt.reject({ code: 'run.git-not-installed', params: {} })
    : receipt.resolve({ status: 'confirmed', locator: { projectId: 'A', taskId: 'launched-T1', taskUuid: 'uuid', runId: 'run-001' } }));
  expect(location.pathname).toBe('/chat');
  expect(host.querySelector('[role="status"]')).not.toBeNull();
  await click(byKey('conversation.sidebar.remoteTaskManagement')); await navigate('/chat');
  expect(text()).toBe(outcome === 'failed' ? 'Requirement T1' : '');
  expect(Boolean(byKey('conversation.composer.removeRemoteBinding'))).toBe(outcome === 'failed');
  expect(document.querySelector('[role="dialog"]')).toBeNull();
});
it('locks the real unbind button until a remote send fails', async () => {
  await mount(boardPath);
  const receipt = deferred<RemoteConversationStartVm>();
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun').mockReturnValue(receipt.promise);
  const create = vi.spyOn(browserApi, 'createConversationRun').mockReturnValue(deferred<never>().promise);
  await prepare(); await click(byKey('acp.send'));
  const chip = byKey('conversation.composer.removeRemoteBinding');
  await click(chip); await click(byKey('acp.send'));
  expect.soft(chip.disabled).toBe(true);
  expect.soft(byKey('conversation.composer.removeRemoteBinding')).toBe(chip);
  expect.soft(create).not.toHaveBeenCalled();
  expect(start).toHaveBeenCalledOnce();
  await act(async () => receipt.reject({ code: 'test.failed', params: {} }));
  expect(byKey('conversation.composer.removeRemoteBinding')?.disabled).toBe(false);
  expect(byKey('acp.send').disabled).toBe(false);
});
it('does not release the T2 send when detached T1 settles', async () => {
  const { snapshot } = await mount(boardPath);
  const first = deferred<RemoteConversationStartVm>();
  const second = deferred<RemoteConversationStartVm>();
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun').mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  await prepare(); await click(byKey('acp.send'));
  snapshot.mockResolvedValue(summary('T2'));
  await navigate(boardPath); await prepare(); await click(byKey('acp.send'));
  await act(async () => first.resolve({ status: 'unknown', locator: null }));
  expect(text()).toBe('Requirement T2');
  expect(byKey('conversation.composer.removeRemoteBinding').disabled).toBe(true);
  await click(byKey('acp.send'));
  expect(start.mock.calls.map(call => call[1])).toEqual(['T1', 'T2']);
  await act(async () => second.reject({ code: 'test.failed', params: {} }));
  expect(byKey('conversation.composer.removeRemoteBinding').disabled).toBe(false);
});
it('owns the workflow preflight before navigation and starts T1 only once after remount', async () => {
  const templateId = 'workflow-template';
  const profiles = await browserApi.getProfiles();
  vi.spyOn(browserApi, 'getWorkflowTemplates').mockResolvedValue({ version: '1', lastUsedTemplateId: templateId, templates: [{
    id: templateId, name: 'Test', isBuiltIn: false, createdAt: '', updatedAt: '',
    workflow: { version: '0.1', id: 'workflow', entry: 'dev', control: {}, nodes: [{ id: 'dev', type: 'worker', executionSlotId: 'slot', profile: profiles.profiles[0].id }], edges: [{ from: 'dev', to: '$end', on: 'success' }] },
    modelBindings: { definitionRevision: '', bindingRevision: 0, bindings: [{ executionSlotId: 'slot', agentId: 'claude-acp' }] },
  }] });
  await mount(boardPath, templateId); await prepare();
  const preflight = deferred<typeof profiles>();
  const load = vi.spyOn(browserApi, 'getProfiles').mockReturnValue(preflight.promise);
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun').mockResolvedValue({ status: 'unknown', locator: null });
  await click(byKey('acp.send'));
  expect(load).toHaveBeenCalledOnce(); expect(start).not.toHaveBeenCalled();
  await navigate(boardPath); await click(byKey('conversation.sidebar.newChat'));
  expect.soft(text()).toBe('');
  await click(byKey('acp.send'));
  await type('Independent draft');
  await act(async () => preflight.resolve(profiles));
  expect(start.mock.calls.map(call => call[1])).toEqual(['T1']);
  expect(text()).toBe('Independent draft');
  expect(location.pathname).toBe('/chat');
  expect(document.querySelector('[role="alertdialog"]')).toBeNull();
});
it('leaves an ordinary draft editable while the previous remote send is in flight', async () => {
  await mount(boardPath);
  const receipt = deferred<RemoteConversationStartVm>();
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun').mockReturnValueOnce(receipt.promise);
  await prepare(); await click(byKey('acp.send'));
  await navigate(boardPath); await click(byKey('conversation.sidebar.newChat'));
  expect(text()).toBe('');
  await type('New ordinary draft');
  expect(byKey('acp.send').disabled).toBe(false);
  await act(async () => receipt.resolve({ status: 'unknown', locator: null }));
  expect(text()).toBe('New ordinary draft');
  expect(document.querySelector('[role="alertdialog"]')).toBeNull();
  expect(start).toHaveBeenCalledOnce();
});
