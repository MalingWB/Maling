import { act, StrictMode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, beforeEach, vi } from 'vitest';
import * as api from '@/api';
import { TooltipProvider } from '@/components/ui/tooltip';
import { RemoteTaskManagementPage } from '@/pages/RemoteTaskManagementPage';
import type {
  AgentRegistryVm, MulticaSettingsVm, RemoteTaskBoardPageVm, RemoteTaskGroupVm, RemoteTaskVm,
  WorkflowTemplate, WorkflowTemplateStore,
} from '@/types';

vi.mock('@/api');
export const reads = vi.mocked(api);
export const space = { id: 'ws-a', name: 'Alpha', slug: 'alpha', provider: 'claude-acp' };
export const other = { ...space, id: 'ws-b', name: 'Beta', slug: 'beta' };
export const scope = { workspaceId: space.id, bindingGeneration: 7 };
export const settings: MulticaSettingsVm = {
  bindingGeneration: scope.bindingGeneration, enabled: true, toggleLocked: false, connected: true,
  workspaces: [space, other], activeWorkspaceId: space.id, patSet: true, daemonIdSet: true,
  multicaBaseUrl: 'https://m.example', multicaAppUrl: 'https://app.example', addressOverrideSet: false,
  connectedAccount: { name: 'Demo', email: 'demo@example.com' },
};
export const group: RemoteTaskGroupVm = {
  issueId: 'issue', issueKey: 'GB-7', issueTitle: 'Refunds', issueStatus: 'in_review',
  projectName: 'Billing', planName: 'December', nextCursor: null,
  tasks: [
    { remoteTaskId: 'one', nodeName: 'Design', round: 1, agentName: 'Designer', status: 'queued' },
    { remoteTaskId: 'two', nodeName: 'Review', round: 2, agentName: 'Reviewer', status: 'queued' },
  ],
};
export const page: RemoteTaskBoardPageVm = { ...scope, runtimeId: 'runtime-a', registrationId: 'reg-a', groups: [group], nextCursor: null };
export const localTask: RemoteTaskVm = {
  id: 'active', workspaceId: space.id, status: 'running', title: 'Local run', issueRef: group.issueId,
  projectId: 'local-project', localTaskId: 'local-task', runId: 'run-a', lastActivityAt: null, kind: null,
};
export const unavailable = { code: 'multica.node-delivery-unavailable', params: {} };
export const agentRegistry: AgentRegistryVm = {
  agents: [{
    agentType: 'agent-a', displayName: 'Agent A', command: 'agent-a', args: [], env: [],
    iconKey: 'agent-a', primaryAgentDir: '/agents/agent-a', projectPrimaryAgentDir: null,
    compatibleAgentDirs: [], supportsSystemPrompt: true, externalSessionSyncSupported: false,
    externalSessionSyncEnabled: false,
  }],
  catalog: [],
};
export const workflowTemplates: WorkflowTemplateStore = {
  version: '1',
  templates: [{
    id: 'tpl-1', name: 'Tpl One', isBuiltIn: false,
    workflow: {} as never, modelBindings: {} as never, createdAt: '', updatedAt: '',
  } as unknown as WorkflowTemplate],
  lastUsedTemplateId: null,
  lastCreatedWorkflow: null,
};
export function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

let root: Root;
let host: HTMLElement;
let mounted = false;
beforeAll(() => {
  // Radix Select calls scrollIntoView, absent in jsdom.
  if (typeof HTMLElement.prototype.scrollIntoView === 'undefined') {
    HTMLElement.prototype.scrollIntoView = () => {};
    return () => { Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView'); };
  }
});

beforeEach(() => {
  mounted = true;
  vi.resetAllMocks();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  reads.getMulticaSettings.mockResolvedValue(settings);
  reads.setActiveMulticaWorkspace.mockImplementation(async activeWorkspaceId => ({ ...settings, activeWorkspaceId }));
  reads.requestMulticaWorkspaceSync.mockResolvedValue(undefined);
  reads.subscribeRemoteTaskUpdates.mockResolvedValue(() => {});
  reads.subscribeRemoteSourceSettingsUpdates.mockResolvedValue(() => {});
  reads.getRemoteTaskBoard.mockResolvedValue(page);
  reads.getRemoteTaskOptions.mockImplementation(async query => ({ ...query, registrationId: page.registrationId, items: [], nextCursor: null }));
  reads.listLocalPendingSubmissions.mockImplementation(async query => ({
    workspaceId: query.workspaceId, bindingGeneration: query.bindingGeneration, runtimeId: page.runtimeId,
    registrationId: query.registrationId ?? page.registrationId, category: query.category, items: [], nextCursor: null,
  }));
  reads.getLocalPendingDraft.mockRejectedValue(unavailable);
  reads.continueLocalPendingSubmission.mockRejectedValue(unavailable);
  reads.recordLocalManualCheck.mockRejectedValue(unavailable);
  reads.reviewLocalDeliveryDefects.mockRejectedValue(unavailable);
  reads.confirmLocalDeliveryDefects.mockRejectedValue(unavailable);
  reads.revokeLocalDeliveryDefects.mockRejectedValue(unavailable);
  reads.submitLocalDelivery.mockRejectedValue(unavailable);
  reads.reviewLocalDeliverySupplement.mockRejectedValue(unavailable);
  reads.saveLocalDeliverySupplement.mockRejectedValue(unavailable);
  reads.reviewLocalDeliveryRevision.mockRejectedValue(unavailable);
  reads.saveLocalDeliveryRevision.mockRejectedValue(unavailable);
  reads.reviewLocalDeliveryEdit.mockRejectedValue(unavailable);
  reads.saveLocalDeliveryEdit.mockRejectedValue(unavailable);
  reads.getRemoteExecutionSummary.mockImplementation(async workspaceId => ({ ...scope, workspaceId, syncComplete: true, tasks: [] }));
  reads.getRemoteExecutionHistory.mockImplementation(async workspaceId => ({ ...scope, workspaceId, syncComplete: true, tasks: [] }));
  reads.getAgentRegistry.mockResolvedValue(agentRegistry);
  reads.getWorkflowTemplates.mockResolvedValue(workflowTemplates);
  reads.openExternalUrl.mockResolvedValue(undefined);
});

afterEach(() => {
  if (mounted) act(() => root.unmount());
  mounted = false;
  host.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

export async function renderPage(strict = false) {
  const onSelectRun = vi.fn();
  const view = <TooltipProvider><RemoteTaskManagementPage onSelectRun={onSelectRun} /></TooltipProvider>;
  await act(async () => root.render(strict ? <StrictMode>{view}</StrictMode> : view));
  return { host, onSelectRun };
}

export async function unmountPage() {
  if (!mounted) return;
  mounted = false;
  await act(async () => root.unmount());
}

export function byId(id: string) {
  const el = document.querySelector<HTMLElement>(`[data-testid="${id}"]`);
  if (!el) throw new Error(`Missing ${id}`);
  return el;
}
export const click = (el: HTMLElement) => act(async () => el.click());
export const press = (el: HTMLElement, key: string) => act(async () => {
  el.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
});
export async function options(id: string) {
  await press(byId(id), 'Enter');
  return [...document.querySelectorAll<HTMLElement>('[role="option"]')];
}
export async function select(id: string, name: string) {
  const option = (await options(id)).find(el => el.textContent === name);
  if (!option) throw new Error(`Missing ${name} in ${id}`);
  await click(option);
}
export const typeInto = (el: HTMLElement, value: string) => act(async () => {
  const prototype = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
});
