import { act, StrictMode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, beforeEach, expect, vi } from 'vitest';
import * as api from '@/api';
import i18n from '@/i18n';
import { TooltipProvider } from '@/components/ui/tooltip';
import { RemoteTaskManagementPage } from '@/pages/RemoteTaskManagementPage';
import type {
  AgentRegistryVm, ConversationWorkspaceVm, LocalDeliveryDraftVm, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery,
  MulticaSettingsVm, RemoteDeliveryOutcomeVm, RemoteQueuePreviewVm, RemoteTaskBoardPageVm, RemoteTaskGroupVm, RemoteTaskVm,
  StartRemoteTaskVm, WorkflowTemplate, WorkflowTemplateStore,
} from '@/types';

vi.mock('@/api');
export const reads = vi.mocked(api);
export const space = { id: 'ws-a', name: 'Alpha', slug: 'alpha', provider: 'claude-acp' };
export const other = { ...space, id: 'ws-b', name: 'Beta', slug: 'beta' };
export const scope = { workspaceId: space.id, bindingGeneration: 7 };
export const settings: MulticaSettingsVm = {
  bindingGeneration: scope.bindingGeneration, enabled: true, toggleLocked: false, connected: true, patSet: true, daemonIdSet: true,
  workspaces: [space, other], activeWorkspaceId: space.id, addressOverrideSet: false,
  multicaBaseUrl: 'https://m.example', multicaAppUrl: 'https://app.example', connectedAccount: { name: 'Demo', email: 'demo@example.com' },
};
export const group: RemoteTaskGroupVm = {
  issueId: 'issue', issueKey: 'GB-7', issueTitle: 'Refunds', issueStatus: 'in_review',
  projectName: 'Billing', planName: 'December', nextCursor: null,
  tasks: [
    { remoteTaskId: 'one', nodeName: 'Design', round: 1, agentName: 'Designer', status: 'queued' },
    { remoteTaskId: 'two', nodeName: 'Review', round: 2, agentName: 'Reviewer', status: 'queued' },
  ],
};
export type SubmissionItem = Extract<LocalPendingItemVm, { kind: 'submission' }>;
/** A pending row as the desktop lists it: unknown until a test says otherwise. */
export function submission(remoteTaskId: string, overrides: Partial<SubmissionItem> = {}): LocalPendingItemVm {
  return { kind: 'submission', remoteTaskId, updatedAt: 1_757_379_600, revision: 2, state: 'unknown', step: 'conclusion', ...overrides };
}
/** The page the desktop answers to a pending read; a continuation keeps the registration it was asked for. */
export function respond(query: LocalPendingQuery, items: LocalPendingItemVm[], options: { nextCursor?: string | null; registrationId?: string } = {}): LocalPendingPageVm {
  return {
    workspaceId: query.workspaceId, bindingGeneration: query.bindingGeneration, runtimeId: page.runtimeId,
    registrationId: options.registrationId ?? page.registrationId, category: query.category,
    items, nextCursor: options.nextCursor ?? null,
  };
}
export const page: RemoteTaskBoardPageVm = { ...scope, runtimeId: 'runtime-a', registrationId: 'reg-a', groups: [group], nextCursor: null };
export const localTask: RemoteTaskVm = {
  id: 'active', workspaceId: space.id, status: 'running', title: 'Local run', issueRef: group.issueId,
  projectId: 'local-project', localTaskId: 'local-task', runId: 'run-a', lastActivityAt: null, kind: null,
};
export const unavailable = { code: 'multica.node-delivery-unavailable', params: {} };
export const project: ConversationWorkspaceVm = { projectId: 'local-project', name: 'Repo', workspacePath: '' };
/** Task "two" of the fixture page, the one the preparation tests run. */
export const locator = { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId: 'two' };
export const readyPreview: RemoteQueuePreviewVm = {
  ...locator, goal: 'Check refunds', materials: ['API notes'], requirements: ['Cover retries'], feedback: null, content: 'task prompt body', canExecute: true,
};
export const absent = (id: string) => document.querySelector(`[data-testid="${id}"]`) === null;
export const contains = (text: string | null | undefined, expected: string[]) => { for (const part of expected) expect(text, part).toContain(part); };
export const outcome = (overrides: Partial<RemoteDeliveryOutcomeVm> = {}): RemoteDeliveryOutcomeVm =>
  ({ revision: 3, conclusion: 'pass', missingResult: false, confirmed: false, submission: { state: 'none' }, ...overrides });
export const started = (overrides: Partial<StartRemoteTaskVm> = {}): StartRemoteTaskVm =>
  ({ remoteTaskId: 'two', runId: 'run-1', runStatus: 'running', runOutcome: null, delivery: outcome(), ...overrides });
/** A writable pass draft that was never submitted; tests override the conclusion, stop and facts they need. */
export function draft(remoteTaskId: string, overrides: Partial<LocalDeliveryDraftVm> = {}): LocalDeliveryDraftVm {
  return {
    remoteTaskId, revision: 2, missingResult: false, conclusion: 'pass', fields: [], attachments: [], defects: [], bugIds: [], bugIdCount: 0,
    confirmed: false, submission: { state: 'none' }, created: [], writable: true, ...overrides,
  };
}
export const agentRegistry: AgentRegistryVm = {
  agents: [{ agentType: 'agent-a', displayName: 'Agent A', command: 'agent-a', args: [], env: [], iconKey: 'agent-a',
    primaryAgentDir: '/agents/agent-a', projectPrimaryAgentDir: null, compatibleAgentDirs: [], supportsSystemPrompt: true,
    externalSessionSyncSupported: false, externalSessionSyncEnabled: false }],
  catalog: [],
};
export const workflowTemplates: WorkflowTemplateStore = {
  version: '1', lastUsedTemplateId: null, lastCreatedWorkflow: null,
  templates: [{ id: 'tpl-1', name: 'Tpl One', isBuiltIn: false, workflow: {}, modelBindings: {}, createdAt: '', updatedAt: '' } as unknown as WorkflowTemplate],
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
  // Radix Select calls scrollIntoView, absent in jsdom; without it the option lists cannot open here.
  if (typeof HTMLElement.prototype.scrollIntoView === 'undefined') HTMLElement.prototype.scrollIntoView = () => {};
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
  for (const read of [reads.requestMulticaWorkspaceSync, reads.openExternalUrl]) read.mockResolvedValue(undefined);
  reads.subscribeRemoteTaskUpdates.mockResolvedValue(() => {});
  reads.subscribeRemoteSourceSettingsUpdates.mockResolvedValue(() => {});
  reads.getRemoteTaskBoard.mockResolvedValue(page);
  reads.getRemoteTaskOptions.mockImplementation(async query => ({ ...query, registrationId: page.registrationId, items: [], nextCursor: null }));
  reads.listLocalPendingSubmissions.mockImplementation(async query => respond(query, []));
  // The delivery commands: each test decides which of them answer.
  for (const write of [reads.recordLocalManualCheck, reads.reviewLocalDelivery, reads.saveLocalDelivery,
    reads.confirmLocalDeliveryDefects, reads.revokeLocalDeliveryDefects, reads.submitLocalDelivery]) write.mockRejectedValue(unavailable);
  for (const read of [reads.getRemoteExecutionSummary, reads.getRemoteExecutionHistory]) {
    read.mockImplementation(async workspaceId => ({ ...scope, workspaceId, syncComplete: true, tasks: [] }));
  }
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
export const press = (el: HTMLElement, key: string) => act(async () => { el.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true })); });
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
/** Opens the preparation sheet of task "two" and fills it for a direct run. */
export async function fillDirect(supplement = '') {
  await click(byId('remote-prepare-two'));
  await act(async () => {});
  await select('remote-queue-project', project.name);
  await select('remote-queue-agent', 'Agent A');
  if (supplement) await typeInto(byId('remote-queue-supplement'), supplement);
}
/** Renders the page, runs task "two" directly and leaves its execution result on screen. */
export async function startTask(result: StartRemoteTaskVm, supplement = '') {
  reads.startRemoteQueuedTask.mockResolvedValue(result);
  reads.getConversationWorkspaces.mockResolvedValue([project]);
  reads.previewRemoteQueuedTask.mockResolvedValue(readyPreview);
  await renderPage();
  await fillDirect(supplement);
  await click(byId('remote-queue-start'));
}
/** Lets queued reads, refreshes and subscriptions run out before the next step. */
export const settle = () => act(async () => { await new Promise<void>(resolve => setTimeout(resolve, 60)); });
/** Counts task rows, group headers and the pending section through the keys that only they translate. */
export function countRenders() {
  const counter = { rows: 0, headers: 0, pending: 0 };
  const keys = { rows: 'remote.board.status.', headers: 'remote.taskManagement.issueStatus.', pending: 'remote.pending.tab.' } as const;
  const fixed = i18n.getFixedT.bind(i18n);
  vi.spyOn(i18n, 'getFixedT').mockImplementation(((...args: Parameters<typeof i18n.getFixedT>) => {
    const translate = fixed(...args);
    return (...tArgs: unknown[]) => {
      for (const part of ['rows', 'headers', 'pending'] as const) {
        if (String(tArgs[0]).startsWith(keys[part])) counter[part] += 1;
      }
      return (translate as (...values: unknown[]) => unknown)(...tArgs);
    };
  }) as typeof i18n.getFixedT);
  return counter;
}
