/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App, workflowRepairTargetFromMissingItems } from '@/App';
import { browserApi } from '@/api/browser';
import { AppProviders } from '@/components/AppProviders';
import i18n from '@/i18n';
import type { ConversationRunModeVm, ForgeSpecVm } from '@/types';
import { forgeHistoryFixture } from './helpers/forge-history-fixture';
import * as runModeValidation from '@/lib/run-mode-validation';

vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));
// jsdom has no Web Workers; graph geometry is independent of project targeting.
vi.mock('@/hooks/useWorkflowLayout', () => ({
  useWorkflowLayout: () => ({ layout: null, pending: true, failed: false }),
}));
vi.mock('@/lib/use-intervention-notifications', () => ({ useInterventionNotifications: vi.fn() }));
vi.mock('@/lib/use-scheduled-notifications', () => ({ useScheduledNotifications: vi.fn() }));
vi.setConfig({ testTimeout: 20_000 });

const workspaces = [
  { projectId: 'atlas', name: 'Atlas', workspacePath: 'D:/Projects/Atlas' },
  { projectId: 'ledger', name: 'Ledger', workspacePath: 'D:/Projects/Ledger' },
];
const initialModes = {
  atlas: { mode: 'auto', autoConfig: { agentType: 'claude-acp', globalGoal: 'Atlas goal' } },
  ledger: { mode: 'direct', directConfig: { agentType: 'codex' }, autoConfig: { agentType: 'codex', globalGoal: 'Ledger goal' } },
} satisfies Record<string, ConversationRunModeVm>;
const management = '/chat/run-modes';
const toolbar = '[data-testid="run-mode-tabs-toolbar"]';
const composer = '[data-conversation-composer="quick"]';
const apply = '[data-apply-project-default]';
const spec: ForgeSpecVm = { specVersion: '1', intent: '', workflows: [] };

let host: HTMLElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', { configurable: true, value: vi.fn() });
  Object.defineProperty(Range.prototype, 'getClientRects', { configurable: true, value: () => [] });
});

afterEach(async () => {
  await act(async () => root?.unmount());
  host?.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
  Reflect.deleteProperty(Range.prototype, 'getClientRects');
  window.localStorage.clear();
});

async function mount(initialPath = management, projects = workspaces, initial: Record<string, ConversationRunModeVm> = initialModes) {
  const fixture = forgeHistoryFixture(false);
  vi.spyOn(browserApi, 'getAppBootstrap').mockImplementation(fixture.getAppBootstrap);
  vi.spyOn(browserApi, 'getConversationWorkspaces').mockResolvedValue(projects);
  vi.spyOn(browserApi, 'getConversationSidebarBootstrap').mockResolvedValue({
    workspaces: projects, pinRefs: [], lastActiveWorkspaceId: null, preferences: {},
  });
  vi.spyOn(browserApi, 'getConversationTaskPage').mockImplementation(async projectId => ({ projectId, tasks: [], errors: [], nextCursor: null }));
  vi.spyOn(browserApi, 'getConversationRecentTaskPage').mockResolvedValue({ tasks: [], errors: [], nextCursor: null });
  vi.spyOn(browserApi, 'getConversationPinnedTaskPage').mockResolvedValue({ tasks: [], errors: [], nextCursor: null });
  const modes: Record<string, ConversationRunModeVm> = structuredClone(initial);
  const read = vi.spyOn(browserApi, 'getConversationRunMode').mockImplementation(async id => {
    if (!modes[id]) return null;
    const directDraftDefault = initial[id]?.directDraftDefault;
    return structuredClone({ ...modes[id], ...(directDraftDefault ? { directDraftDefault } : {}) });
  });
  const save = vi.spyOn(browserApi, 'saveConversationRunMode').mockImplementation(async (id, mode) => { modes[id] = structuredClone(mode); });
  window.history.replaceState(null, '', initialPath);
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () => root.render(<AppProviders><App /></AppProviders>));
  return { read, save, modes };
}

const navigate = (path: string) => act(async () => {
  window.history.pushState({}, '', path);
  window.dispatchEvent(new PopStateEvent('popstate'));
});

function element(selector: string, within: ParentNode = document) {
  const node = within.querySelector<HTMLElement>(selector);
  expect(node, selector).not.toBeNull();
  return node!;
}

function labelledButton(label: string, within: ParentNode = document) {
  const node = [...within.querySelectorAll('button')].find(b => b.getAttribute('aria-label') === label || b.textContent === label);
  expect(node, label).toBeDefined();
  return node!;
}
const click = (el: HTMLElement) => act(async () => { el.click(); });
const dialog = () => element('[role="dialog"]');
const dialogButton = (key: string) => labelledButton(i18n.t(key), dialog());
const confirmApply = () => click(dialogButton('runMode.applyTargetDialogApply'));
const confirmForge = () => click(dialogButton('runMode.forgeTargetDialogStart'));
const cancel = () => click(dialogButton('common.cancel'));
const quickWorkspace = () => element(`${composer} [data-conversation-workspace-value]`).textContent;
const modelValue = () => element(`${composer} [data-acp-config-value]`).textContent;

function typeDraft(value: string) {
  return act(async () => {
    const textarea = element(`${composer} textarea`);
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, value);
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function openDropdown(trigger: HTMLElement) {
  return act(async () => {
    const event = new MouseEvent('pointerdown', { bubbles: true, button: 0 });
    Object.defineProperty(event, 'pointerType', { value: 'mouse' });
    trigger.dispatchEvent(event);
  });
}

async function pickDirectModel(name: string) {
  await openDropdown(element(`${composer} [data-acp-config-value]`).closest('button')!);
  await click(element('[data-slot="dropdown-menu-sub-trigger"]'));
  const option = [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"]')]
    .find(item => item.textContent?.includes(name));
  expect(option, name).toBeDefined();
  await click(option!);
}

async function pickQuickWorkspace(name: string) {
  await click(element(`${composer} [data-context-control="workspace"]`));
  const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')]
    .find(item => item.textContent === name);
  expect(option, name).toBeDefined();
  await click(option!);
  expect(quickWorkspace()).toBe(name);
}

async function mountRemoteBoard(atlas: ConversationRunModeVm = initialModes.atlas) {
  const workspace = { id: 'team', name: 'Team', slug: 'team', provider: 'claude-acp' };
  const scope = { workspaceId: workspace.id, bindingGeneration: 0, runtimeId: 'runtime', registrationId: 'reg' };
  const locator = { ...scope, remoteTaskId: 'remote-1' };
  vi.spyOn(browserApi, 'getMulticaSettings').mockResolvedValue({
    ...await browserApi.getMulticaSettings(), enabled: true, connected: true, patSet: true, daemonIdSet: true,
    bindingGeneration: scope.bindingGeneration, workspaces: [workspace], activeWorkspaceId: workspace.id,
  });
  vi.spyOn(browserApi, 'getRemoteTaskBoard').mockResolvedValue({
    ...scope, nextCursor: null, execution: 'ready', groups: [{
      issueId: 'issue', issueKey: 'GB-7', issueTitle: 'Refunds', issueStatus: 'in_progress', projectName: null, nextCursor: null,
      projectId: null, autoExecutable: false,
      tasks: [{ remoteTaskId: locator.remoteTaskId, autoExecute: null, nodeName: 'Design', round: 2, agentName: 'Designer', status: 'queued', isNodeTask: true }],
    }],
  });
  vi.spyOn(browserApi, 'getRemoteTaskOptions').mockResolvedValue({ ...scope, projectId: null, items: [], nextCursor: null });
  vi.spyOn(browserApi, 'listLocalPendingSubmissions').mockImplementation(async query => ({
    ...scope, category: query.category, items: [], nextCursor: null,
  }));
  vi.spyOn(browserApi, 'getRemoteExecutionSummary').mockResolvedValue({ ...scope, syncComplete: true, tasks: [] });
  const sourceContent = '  Body from the server\r\n';
  vi.spyOn(browserApi, 'previewRemoteQueuedTask').mockResolvedValue({
    ...locator, goal: 'Refunds', materials: [], outputFields: [], handoff: 'Handoff with prior work', content: sourceContent, execution: 'ready',
  });
  const start = vi.spyOn(browserApi, 'startRemoteQueuedTask');
  const create = vi.spyOn(browserApi, 'createConversationRun');
  const config = { agentType: 'claude-acp', modelId: 'glm-5.2-hs', permissionMode: 'ask', autoAccept: true };
  await mount('/chat/remote-tasks', workspaces, { atlas, ledger: { mode: 'direct', directConfig: config } });
  const execute = () => click(element('[data-testid="remote-execute-remote-1"]'));
  const send = () => labelledButton(i18n.t('acp.send'), element(composer));
  const text = () => (element(`${composer} textarea`) as HTMLTextAreaElement).value;
  return { locator, sourceContent, config, start, create, execute, send, text };
}

it.each(['direct', 'workflow'] as const)('links only remote %s headers to requirements without a delivery banner', async runMode => {
  const completed = await browserApi.getConversationRun('default', 'mock-task', 'run-052');
  vi.spyOn(browserApi, 'getConversationRun').mockImplementation(async (projectId, taskId, runId) => ({
    ...structuredClone(completed), projectId, taskId, taskUuid: `${taskId}-uuid`, runId, runMode, remoteManaged: taskId === 'remote',
  }));
  await mount('/chat/projects/atlas/tasks/local/runs/run-052');
  const shortcuts = () => host.querySelectorAll<HTMLButtonElement>(`button[aria-label="${i18n.t('conversation.sidebar.remoteTaskManagement')}"]`);
  expect(element('h1').textContent).toBe('local');
  expect(shortcuts()).toHaveLength(0);
  await navigate('/chat/projects/atlas/tasks/remote/runs/run-052');
  expect(element('h1').textContent).toBe('remote');
  expect(shortcuts()).toHaveLength(1);
  expect(host.querySelector('[data-testid="remote-delivery-notice"]')).toBeNull();
  await click(shortcuts()[0]);
  expect(location.pathname).toBe('/chat/remote-tasks');
});

it('previews into an editable home draft; only send claims the task, with the full selected project config', async () => {
  const updates = vi.spyOn(browserApi, 'subscribeRemoteTaskUpdates');
  const { locator, sourceContent, config, start, create, execute, send, text } = await mountRemoteBoard();
  await execute();
  expect(location.pathname).toBe('/chat');
  expect(element(composer).textContent).toContain('GB-7 · Design');
  expect(text()).toContain('Body from the server');
  expect(text()).toContain('Handoff with prior work');
  expect(text()).toContain(i18n.t('remote.queue.supplementLabel'));
  expect(labelledButton(i18n.t('conversation.home.auto'), element(composer)).disabled).toBe(true);
  expect(element(composer).querySelector(`[aria-label="${i18n.t('scheduled.composer.moreSendOptions')}"]`)).toBeNull();
  expect(start).not.toHaveBeenCalled();
  await typeDraft('Edited requirement and additional instructions');
  await pickQuickWorkspace('Ledger');
  expect(text()).toBe('Edited requirement and additional instructions');
  const failure = { code: 'multica.claim-invalid-field', params: { field: 'task.flow.inputs' } };
  start.mockRejectedValueOnce(failure);
  await act(async () => { const button = send(); button.click(); button.click(); });
  vi.mocked(browserApi.getConversationSidebarBootstrap).mockClear();
  await act(async () => { for (const [notify] of updates.mock.calls) notify(null, undefined, failure.code); });
  expect(browserApi.getConversationSidebarBootstrap).toHaveBeenCalledTimes(1);
  expect(document.querySelector('[role="alertdialog"]')).toBeNull();
  expect(element(composer).textContent?.split(failure.params.field)).toHaveLength(2);
  expect(start).toHaveBeenCalledExactlyOnceWith({ locator, sourceContent, input: expect.objectContaining({
    projectId: 'ledger', content: text(), runMode: 'direct', directConfig: expect.objectContaining(config),
  }) });
  expect(start.mock.calls[0][0].input).not.toHaveProperty('remoteTask');
  expect(text()).toBe('Edited requirement and additional instructions');
  expect(send().disabled).toBe(false);
  vi.spyOn(browserApi, 'getConversationRun').mockReturnValue(new Promise(() => {}));
  start.mockResolvedValueOnce({ projectId: 'ledger', taskId: 'accepted', taskUuid: 'uuid', runId: 'run-001' });
  await click(send());
  expect(location.pathname).toBe('/chat/projects/ledger/tasks/accepted/runs/run-001');
  expect(create).not.toHaveBeenCalled();
});

it('validates a Workflow draft and forwards its template instead of falling through to ordinary creation', async () => {
  const validation = vi.spyOn(runModeValidation, 'validateWorkflowTemplateForConversationStartWithFreshProfiles').mockResolvedValue([]);
  const { locator, start, create, execute, send } = await mountRemoteBoard({ mode: 'workflow', workflowTemplateId: 'default' });
  start.mockRejectedValue({ code: 'delivery.conflict', params: {} });
  await execute();
  await typeDraft('Recheck the review comments');
  await click(send());
  expect(validation.mock.calls[0][0]).toBe('default');
  expect(start).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    locator, input: expect.objectContaining({ projectId: 'atlas', runMode: 'workflow', workflowTemplateId: 'default', content: 'Recheck the review comments' }),
  }));
  expect(create).not.toHaveBeenCalled();
});

it('parks the home draft while editing a remote task and restores it after acceptance', async () => {
  const { start, create, execute, send, text } = await mountRemoteBoard();
  await navigate('/chat');
  await pickQuickWorkspace('Ledger');
  await typeDraft('Unsent local notes');
  const picker = element(`${composer} input[type="file"]`);
  Object.defineProperty(picker, 'files', { value: [new File(['local'], 'private.txt', { type: 'text/plain' })] });
  await act(async () => { picker.dispatchEvent(new Event('change', { bubbles: true })); });
  expect(element(composer).textContent).toContain('private.txt');
  await navigate('/chat/remote-tasks');
  await execute();
  expect(location.pathname).toBe('/chat');
  expect(quickWorkspace()).toBe('Ledger');
  expect(text()).toContain('Body from the server');
  expect(text()).not.toContain('Unsent local notes');
  expect(element(composer).textContent).not.toContain('private.txt');
  await typeDraft('Keep this edit');
  await navigate('/chat/remote-tasks');
  await execute();
  expect(text()).toBe('Keep this edit');
  expect(start).not.toHaveBeenCalled();
  vi.spyOn(browserApi, 'getConversationRun').mockReturnValue(new Promise(() => {}));
  start.mockResolvedValueOnce({ projectId: 'ledger', taskId: 'accepted', taskUuid: 'uuid', runId: 'run-001' });
  await click(send());
  expect(start.mock.calls[0][0].input.content).toBe('Keep this edit');
  await navigate('/chat');
  expect(text()).toBe('Unsent local notes');
  expect(element(composer).textContent).toContain('private.txt');
  expect(create).not.toHaveBeenCalled();
});

it('removes only the task binding and restores the parked draft once after a normal send', async () => {
  const { start, create, execute, send, text } = await mountRemoteBoard();
  await navigate('/chat');
  await typeDraft('Original Atlas notes');
  await navigate('/chat/remote-tasks');
  await execute();
  await pickQuickWorkspace('Ledger');
  await typeDraft('Keep this edit');
  await click(labelledButton(i18n.t('conversation.composer.removeRemoteTask'), element(composer)));
  expect(text()).toBe('Keep this edit');
  await click(send());
  expect(create).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ content: 'Keep this edit', projectId: 'ledger' }));
  expect(start).not.toHaveBeenCalled();
  await navigate('/chat');
  expect(quickWorkspace()).toBe('Atlas');
  expect(text()).toBe('Original Atlas notes');
});

it('does not redirect a user who left the composer before the start receipt arrived', async () => {
  const { start, create, execute, send, text } = await mountRemoteBoard();
  await navigate('/chat');
  await typeDraft('Original Atlas notes');
  await navigate('/chat/remote-tasks');
  await execute();
  await pickQuickWorkspace('Ledger');
  const receipt = { projectId: 'ledger', taskId: 'accepted', taskUuid: 'uuid', runId: 'run-001' };
  let finish!: () => void;
  start.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(receipt); }));
  await click(send());
  expect(start).toHaveBeenCalledTimes(1);
  await navigate('/chat/remote-tasks');
  await execute();
  expect(location.pathname).toBe('/chat/remote-tasks');
  expect(document.body.textContent).toContain(i18n.t('acp.processing'));
  await navigate('/chat/agents');
  await act(async () => finish());
  expect(location.pathname).toBe('/chat/agents');
  expect(create).not.toHaveBeenCalled();
  await navigate('/chat');
  expect(quickWorkspace()).toBe('Atlas');
  expect(text()).toBe('Original Atlas notes');
});

async function browseWorkflow() {
  const tab = labelledButton(i18n.t('runMode.workflowSection'), element(toolbar));
  await act(async () => { tab.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })); });
  expect(tab.getAttribute('aria-selected')).toBe('true');
  return labelledButton(i18n.t('taskList.create.workflowTemplate'));
}

async function pickLedger() {
  await click(element('[role="combobox"]', dialog()));
  const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(el => el.textContent?.includes('Ledger'));
  expect(option, 'Ledger option').toBeDefined();
  await click(option!);
  expect(element('[role="combobox"]', dialog()).textContent).toBe('Ledger');
}

async function openForge() {
  const picker = await browseWorkflow();
  const name = picker.textContent!;
  await click(picker);
  await click(labelledButton(i18n.t('runMode.forgeModifyTemplate', { name })));
  return name;
}

it('uses the submitted project, template, worker and dependency when locating a preflight issue', () => {
  const item = { params: { workflowTemplateId: 'template', nodeId: 'verify', dependencyId: 'script', projectId: 'untrusted' } };
  expect(workflowRepairTargetFromMissingItems([item], 'ledger')).toEqual({ ...item.params, projectId: 'ledger' });
  expect(workflowRepairTargetFromMissingItems([{ params: { workflowTemplateId: 'template', dependencyId: 'script' } }], 'atlas')).toBeNull();
});

it.each([['zero projects', []], ['registered projects', workspaces]] as const)('browses shared templates with %s and no project mode I/O', async (_case, projects) => {
  const { read, save } = await mount(management, [...projects]);
  expect(document.querySelector('[data-testid="run-mode-project-selector"]')).toBeNull();
  const picker = await browseWorkflow();
  expect(picker.textContent?.trim()).toBeTruthy();
  await click(picker);
  expect(labelledButton(i18n.t('taskList.create.newWorkflowTemplate'))).toBeDefined();
  expect(read).not.toHaveBeenCalled();
  expect(save).not.toHaveBeenCalled();
});

it('cancels the target choice without reading or writing either project', async () => {
  const { read, save } = await mount();
  await browseWorkflow();
  await click(element(apply));
  await pickLedger();
  await cancel();
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(read).not.toHaveBeenCalled();
  expect(save).not.toHaveBeenCalled();
});

it('does not write when a confirmed target read completes after cancellation', async () => {
  const { read, save } = await mount();
  let finish!: (mode: ConversationRunModeVm) => void;
  read.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  await browseWorkflow();
  await click(element(apply));
  await pickLedger();
  await confirmApply();
  expect(read.mock.calls).toEqual([['ledger']]);
  await cancel();
  await act(async () => finish(initialModes.ledger));
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(save).not.toHaveBeenCalled();
});

it('uses the onboarding model for each new Direct conversation in a configured workspace', async () => {
  const defaultConfig = { agentType: 'claude-acp', modelId: 'glm-5.2-hs' };
  const oldConfig = { agentType: 'claude-acp', modelId: 'default' };
  const atlas = { mode: 'auto' as const, directConfig: oldConfig, directDraftDefault: defaultConfig,
    autoConfig: initialModes.atlas.autoConfig };
  const create = vi.spyOn(browserApi, 'createConversationRun');
  const { save } = await mount('/chat', workspaces, { ...initialModes, atlas });
  const tab = (key: string) => labelledButton(i18n.t(key), element(composer));
  await act(async () => tab('conversation.home.direct').dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })));
  expect(element(composer).textContent).toContain('GLM 5.2');
  expect(save.mock.calls.at(-1)?.[1]?.directConfig).toEqual(oldConfig);

  await typeDraft('Use the configured model');
  await click(labelledButton(i18n.t('acp.send'), element(composer)));
  expect(create).toHaveBeenCalledWith(expect.objectContaining({ projectId: 'atlas', runMode: 'direct', directConfig: expect.objectContaining(defaultConfig) }));
});

it.each(['selectable', 'read-only'] as const)('shows and sends the onboarding provider default (%s)', async (control) => {
  const agentType = 'claude-acp';
  if (control === 'read-only') {
    const registry = await browserApi.getAgentRegistry();
    vi.spyOn(browserApi, 'getAgentRegistry').mockResolvedValue({
      ...registry,
      agents: registry.agents.map(agent => agent.agentType === agentType
        ? { ...agent, supportedModels: [], configOptions: [] }
        : agent),
    });
  }
  const create = vi.spyOn(browserApi, 'createConversationRun');
  await mount('/chat', workspaces, { ...initialModes, atlas: {
    mode: 'direct',
    directConfig: { agentType, modelId: 'glm-5.2-hs', permissionMode: 'ask' },
    directDraftDefault: { agentType, modelId: null },
  } });

  const label = '供应商默认';
  const model = element(`${composer} [data-acp-config-value]`);
  expect(model.textContent).toBe(label);
  if (control === 'selectable') {
    await openDropdown(model.closest('button')!);
    await click(element('[data-slot="dropdown-menu-sub-trigger"]'));
    expect(element('[role="menuitemradio"][aria-checked="true"]').textContent).toBe(label);
  } else {
    expect(model.closest('button')).toBeNull();
  }

  await typeDraft('Use the provider default');
  await click(labelledButton(i18n.t('acp.send'), element(composer)));
  expect(create).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    projectId: 'atlas', runMode: 'direct', directConfig: expect.objectContaining({ agentType, permissionMode: 'ask' }),
  }));
  expect(create.mock.calls[0][0].directConfig?.modelId).toBeUndefined();
});

it('sends the model picked for the draft and restores the onboarding model for a new draft', async () => {
  const defaultConfig = { agentType: 'claude-acp', modelId: 'glm-5.2-hs' };
  const override = { agentType: defaultConfig.agentType, modelId: 'default' };
  const create = vi.spyOn(browserApi, 'createConversationRun');
  await mount('/chat', workspaces, { ...initialModes, atlas: { mode: 'direct', directDraftDefault: defaultConfig } });

  expect(modelValue()).toBe('GLM 5.2');
  await pickDirectModel('Default (recommended)');
  expect(modelValue()).toContain('Default (recommended)');

  await navigate('/chat/agents');
  await navigate('/chat');
  expect(modelValue()).toContain('Default (recommended)');
  await typeDraft('Use the model picked for this draft');
  await click(labelledButton(i18n.t('acp.send'), element(composer)));
  expect(create).toHaveBeenCalledWith(expect.objectContaining({ projectId: 'atlas', runMode: 'direct', directConfig: expect.objectContaining(override) }));
  await navigate('/chat');
  expect(modelValue()).toBe('GLM 5.2');
});

it('keeps the effective Direct configuration when creating a scheduled task from the draft', async () => {
  const profile = { agentType: 'claude-acp', modelId: 'glm-5.2-hs', configOptions: { effort: 'high' } };
  const permission = { permissionMode: 'ask', autoAccept: true };
  const saved = { agentType: profile.agentType, modelId: 'default', ...permission, configOptions: { effort: 'low' } };
  const schedule = vi.spyOn(browserApi, 'createScheduledTask');
  const { save } = await mount('/chat', workspaces, {
    ...initialModes, atlas: { mode: 'direct', directConfig: saved, directDraftDefault: profile },
  });

  const switchSubmission = async (label: string) => {
    await openDropdown(labelledButton(i18n.t('scheduled.composer.moreSendOptions'), element(composer)));
    const option = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
      .find(item => item.textContent?.includes(label));
    expect(option, label).toBeDefined();
    await click(option!);
  };

  await typeDraft('Schedule using the current draft configuration');
  expect(modelValue()).toContain('GLM 5.2');
  await switchSubmission(i18n.t('scheduled.composer.create'));
  expect(modelValue()).toContain('GLM 5.2');
  await switchSubmission(i18n.t('acp.send'));
  expect(modelValue()).toContain('GLM 5.2');
  await switchSubmission(i18n.t('scheduled.composer.create'));
  await click(labelledButton(i18n.t('scheduled.dialog.done'), element('[data-scheduled-task-config-panel]')));
  await click(labelledButton(i18n.t('scheduled.composer.create'), element(composer)));

  expect(schedule).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    projectId: 'atlas', runMode: 'direct', content: 'Schedule using the current draft configuration',
    directConfig: expect.objectContaining({ ...profile, ...permission }),
  }));
  expect(save).not.toHaveBeenCalled();
});

it('restores each workspace model choice until the draft is submitted', async () => {
  const profile = { agentType: 'claude-acp', modelId: 'glm-5.2-hs' };
  const mode = { mode: 'direct' as const, directDraftDefault: profile };
  const create = vi.spyOn(browserApi, 'createConversationRun');
  await mount('/chat', workspaces, { atlas: mode, ledger: mode });

  await typeDraft('Keep the same draft');
  await pickDirectModel('Default (recommended)');
  await pickQuickWorkspace('Ledger');
  expect(modelValue()).toBe('GLM 5.2');
  await pickDirectModel('Default (recommended)');
  await pickQuickWorkspace('Atlas');
  expect((element(`${composer} textarea`) as HTMLTextAreaElement).value).toBe('Keep the same draft');
  expect(modelValue()).toBe('Default (recommended)');
  await click(labelledButton(i18n.t('acp.send'), element(composer)));
  expect(create).toHaveBeenCalledWith(expect.objectContaining({
    projectId: 'atlas', content: 'Keep the same draft', directConfig: expect.objectContaining({ ...profile, modelId: 'default' }),
  }));
  await navigate('/chat');
  expect(modelValue()).toBe('GLM 5.2');
  await pickQuickWorkspace('Ledger');
  expect(modelValue()).toBe('GLM 5.2');
});

it('applies to Ledger only and leaves the home composer on Atlas with its original default', async () => {
  const { read, save, modes } = await mount('/chat');
  expect(quickWorkspace()).toBe('Atlas');
  await navigate(management);
  read.mockClear();
  await browseWorkflow();
  await click(element(apply));
  await pickLedger();
  expect(read).not.toHaveBeenCalled();
  await confirmApply();
  expect(read.mock.calls).toEqual([['ledger']]);
  expect(save.mock.calls).toEqual([['ledger', expect.objectContaining({ ...initialModes.ledger, mode: 'workflow', workflowTemplateId: expect.any(String) })]]);
  expect(modes.atlas).toEqual(initialModes.atlas);
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  await navigate('/chat');
  expect(quickWorkspace()).toBe('Atlas');
  expect(element(`${composer} [role="tab"][aria-selected="true"]`).textContent).toBe(i18n.t('conversation.home.auto'));
});

it('keeps ordinary quick-chat mode changes independent of management confirmation', async () => {
  const { save } = await mount('/chat');
  save.mockRejectedValueOnce({ code: 'app.unexpected', params: {} });
  const tab = labelledButton(i18n.t('conversation.home.workflow'), element(composer));
  await act(async () => { tab.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })); });
  expect(save).toHaveBeenCalledWith('atlas', expect.objectContaining({ mode: 'workflow' }));
  expect(document.querySelector('[role="dialog"], [role="alertdialog"]')).toBeNull();
});

it.each(['read', 'save'] as const)('keeps a failed %s local and retries the selected target', async failure => {
  const { read, save, modes } = await mount();
  await browseWorkflow();
  await click(element(apply));
  await pickLedger();
  (failure === 'read' ? read : save).mockRejectedValueOnce(new Error(`fixture ${failure} refused`));
  await confirmApply();
  expect(element('[role="alert"]', dialog()).textContent?.trim()).toBeTruthy();
  expect(element('[role="combobox"]', dialog()).textContent).toBe('Ledger');
  expect(save).toHaveBeenCalledTimes(failure === 'read' ? 0 : 1);
  expect(modes).toEqual(initialModes);
  await confirmApply();
  expect(read.mock.calls).toEqual([['ledger'], ['ledger']]);
  expect(save.mock.calls.map(([id]) => id)).toEqual(failure === 'read' ? ['ledger'] : ['ledger', 'ledger']);
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(modes.ledger.mode).toBe('workflow');
  expect(modes.atlas).toEqual(initialModes.atlas);
});

it('discards a late Forge result after cancel and reopen, even for the same target', async () => {
  const { save } = await mount();
  let finish!: (value: ForgeSpecVm) => void;
  const forge = vi.spyOn(browserApi, 'forgeFromWorkflow').mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  await openForge();
  await pickLedger();
  await confirmForge();
  expect(forge).toHaveBeenCalledOnce();
  await cancel();
  await openForge();
  await pickLedger();
  await act(async () => finish(spec));
  expect(location.pathname).toBe(management);
  expect(element('[role="combobox"]', dialog()).textContent).toBe('Ledger');
  await cancel();
  await navigate('/chat');
  expect(quickWorkspace()).toBe('Atlas');
  expect(save).not.toHaveBeenCalled();
});

it('does not bind a plain Direct message to a template merely because it names a workflow', async () => {
  const direct = { agentType: 'claude-acp', modelId: 'glm-5.2-hs' };
  const create = vi.spyOn(browserApi, 'createConversationRun');
  const project = vi.spyOn(browserApi, 'forgeFromWorkflow');
  await mount('/chat', workspaces, { ...initialModes, atlas: { mode: 'direct', directConfig: direct, directDraftDefault: direct } });
  await typeDraft('把发布工作流的最后一步改为人工复核');
  await click(labelledButton(i18n.t('acp.send'), element(composer)));
  expect(create).toHaveBeenCalledTimes(1);
  expect(create.mock.calls[0][0]).toMatchObject({ projectId: 'atlas', runMode: 'direct' });
  expect(create.mock.calls[0][0]).not.toHaveProperty('forgeSourceTemplateId');
  expect(project).not.toHaveBeenCalled();
});

it('sends a natural-language revision against the explicitly selected template only on manual Send', async () => {
  const direct = { agentType: 'claude-acp', modelId: 'glm-5.2-hs' };
  const create = vi.spyOn(browserApi, 'createConversationRun');
  const project = vi.spyOn(browserApi, 'forgeFromWorkflow').mockResolvedValue(spec);
  await mount(management, workspaces, { ...initialModes, ledger: { mode: 'direct', directConfig: direct, directDraftDefault: direct } });
  await openForge();
  await pickLedger();
  await confirmForge();
  expect(project).toHaveBeenCalledTimes(1);
  expect(create).not.toHaveBeenCalled();
  const [templateId] = project.mock.calls[0];
  const instruction = '保留原步骤，在最后增加人工复核';
  await typeDraft(instruction);
  await click(labelledButton(i18n.t('acp.send'), element(composer)));
  expect(create).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    projectId: 'ledger', runMode: 'direct', forgeSourceTemplateId: templateId, content: instruction,
  }));
});

it('hands off a confirmed Forge draft to the actual Ledger composer without rewriting defaults', async () => {
  const { read, save, modes } = await mount('/chat');
  expect(quickWorkspace()).toBe('Atlas');
  await navigate(management);
  read.mockClear();
  const forge = vi.spyOn(browserApi, 'forgeFromWorkflow').mockResolvedValue(spec);
  const name = await openForge();
  await pickLedger();
  expect(forge).not.toHaveBeenCalled();
  expect(read).not.toHaveBeenCalled();
  await confirmForge();
  expect(forge).toHaveBeenCalledOnce();
  expect(location.pathname).toBe('/chat');
  expect(quickWorkspace()).toBe('Ledger');
  expect(element(composer).textContent).toContain(i18n.t('conversation.composer.forgeBindingTag', { title: name }));
  expect(save).not.toHaveBeenCalled();
  expect(modes.atlas).toEqual(initialModes.atlas);
});
