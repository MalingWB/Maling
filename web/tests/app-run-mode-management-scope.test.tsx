/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { AppProviders } from '@/components/AppProviders';
import i18n from '@/i18n';
import type { ConversationRunModeVm, ForgeSpecVm } from '@/types';
import { forgeHistoryFixture } from './helpers/forge-history-fixture';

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
});

afterEach(async () => {
  await act(async () => root?.unmount());
  host?.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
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

  const typeDraft = (value: string) => act(async () => {
    const textarea = element(`${composer} textarea`);
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, value);
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await typeDraft('Use the configured model');
  await click(labelledButton(i18n.t('acp.send'), element(composer)));
  expect(create).toHaveBeenCalledWith(expect.objectContaining({ projectId: 'atlas', runMode: 'direct', directConfig: expect.objectContaining(defaultConfig) }));
});

it('sends the model picked for the draft and restores the onboarding model for a new draft', async () => {
  const defaultConfig = { agentType: 'claude-acp', modelId: 'glm-5.2-hs' };
  const override = { agentType: defaultConfig.agentType, modelId: 'default' };
  const create = vi.spyOn(browserApi, 'createConversationRun');
  await mount('/chat', workspaces, { ...initialModes, atlas: { mode: 'direct', directDraftDefault: defaultConfig } });

  const modelValue = () => element(`${composer} [data-acp-config-value]`);
  expect(modelValue().textContent).toBe('GLM 5.2');
  await act(async () => {
    const event = new MouseEvent('pointerdown', { bubbles: true, button: 0 });
    Object.defineProperty(event, 'pointerType', { value: 'mouse' });
    modelValue().closest('button')!.dispatchEvent(event);
  });
  await click(element('[data-slot="dropdown-menu-sub-trigger"]'));
  const option = [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"]')]
    .find(item => item.textContent?.includes('Default (recommended)'));
  expect(option).toBeDefined();
  await click(option!);
  expect(modelValue().textContent).toContain('Default (recommended)');

  await navigate('/chat/agents');
  await navigate('/chat');
  expect(modelValue().textContent).toContain('Default (recommended)');
  await act(async () => {
    const textarea = element(`${composer} textarea`);
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, 'Use the model picked for this draft');
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await click(labelledButton(i18n.t('acp.send'), element(composer)));
  expect(create).toHaveBeenCalledWith(expect.objectContaining({ projectId: 'atlas', runMode: 'direct', directConfig: expect.objectContaining(override) }));
  await navigate('/chat');
  expect(modelValue().textContent).toBe('GLM 5.2');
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
