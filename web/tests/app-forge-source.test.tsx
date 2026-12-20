/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { AppProviders } from '@/components/AppProviders';
import { invalidatePluginInventory } from '@/lib/plugin-inventory-cache';
import i18n from '@/i18n';
import { directFixture, forgeMaterialFixture, materialLocators } from './helpers/forge-material-fixture';
import { forgeHistoryFixture } from './helpers/forge-history-fixture';

// Real App, two workspaces, real ACP header/message actions and home composer. No native calls or provider.
vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));
vi.mock('@/lib/use-intervention-notifications', () => ({ useInterventionNotifications: vi.fn() }));
vi.mock('@/lib/use-scheduled-notifications', () => ({ useScheduledNotifications: vi.fn() }));
vi.setConfig({ testTimeout: 20_000 }); // The full App and ACP mount can take >5s on a low-memory desktop.
const source = '/chat/projects/ledger/tasks/plain/runs/run-001';
const text = 'Fixture summary';
const onboardingOnly = { mode: 'workflow', directDraftDefault: { agentType: 'claude-acp', modelId: 'glm-5.2-hs' } } as const;
const action = (key: string) => document.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t(key)}"]`)!;
const quick = () => document.querySelector<HTMLElement>('[data-conversation-composer="quick"]')!;
const input = () => quick().querySelector('textarea')!;
const send = () => [...quick().querySelectorAll('button')].find(button => button.textContent === i18n.t('acp.send'))!;
const navigate = (path: string) => act(async () => {
  window.history.pushState({}, '', path);
  window.dispatchEvent(new PopStateEvent('popstate'));
});
const typeDraft = (value: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input(), value);
  input().dispatchEvent(new Event('input', { bubbles: true }));
});
let dispose: (() => Promise<void>) | undefined;
beforeEach(() => {
  invalidatePluginInventory(null);
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
});
afterEach(async () => { await dispose?.(); dispose = undefined; vi.restoreAllMocks(); vi.unstubAllGlobals(); });
async function mount() {
  const run = await browserApi.getConversationRun('default', 'mock-task', 'run-052');
  const session = (await browserApi.getAcpSession('default', 'mock-task', 'run-052', 'round-001', 'dev', 'attempt-001'))!;
  const fixture = forgeHistoryFixture();
  for (const key of ['getAppBootstrap', 'getConversationWorkspaces', 'getConversationSidebarBootstrap'] as const) {
    vi.spyOn(browserApi, key).mockImplementation(fixture[key]);
  }
  vi.spyOn(browserApi, 'getConversationRunMode').mockResolvedValue(onboardingOnly);
  vi.spyOn(browserApi, 'getConversationRun').mockResolvedValue({ ...run, projectId: 'ledger', taskId: 'plain', taskUuid: 'ledger-plain-uuid', runId: 'run-001' });
  vi.spyOn(browserApi, 'getAcpSession').mockResolvedValue({ ...session, events: [
    { id: 'reply', seq: 1, timestamp: '2026-11-27T00:00:00Z', kind: 'textDelta', content: 'Fixture reply', raw: {} },
  ], eventPage: { loadedCount: 1, total: 1, oldestSeq: 1, newestSeq: 1, hasNewer: false, hasOlder: false } });
  const create = vi.spyOn(browserApi, 'createConversationRun').mockRejectedValue(new Error('must not send'));
  const digest = vi.spyOn(browserApi, 'forgeSourceDigest');
  window.history.replaceState(null, '', source);
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  dispose = async () => { await act(async () => root.unmount()); host.remove(); };
  await act(async () => root.render(<AppProviders><App /></AppProviders>));
  expect(action('forge.entry.fromHere')).toBeTruthy();
  return { create, digest };
}

it.each(['draft', 'onboarding-only', 'direct', 'package', 'unavailable'] as const)('hands off mixed Role/Skill/Plugin through real Context Management (%s)', async (branch) => {
  const fixture = forgeMaterialFixture(branch === 'direct' || branch === 'package');
  const expected = branch === 'package' ? [
    ...materialLocators.slice(0, 2),
    { catalog: 'pluginPackage', source: 'global', pluginId: 'fixture-tools', excludedAssetIds: ['fixture.report'] },
  ] : materialLocators;
  vi.spyOn(browserApi, 'getProfiles').mockImplementation(fixture.getProfiles);
  vi.spyOn(browserApi, 'listGlobalSkills').mockImplementation(fixture.listGlobalSkills);
  vi.spyOn(browserApi, 'listInstalledPlugins').mockImplementation(fixture.listInstalledPlugins);
  const mode = vi.spyOn(browserApi, 'getConversationRunMode').mockImplementation(fixture.getConversationRunMode);
  if (branch === 'unavailable') mode.mockRejectedValue({ code: 'app.unexpected', params: {} });
  if (branch === 'onboarding-only') mode.mockResolvedValue(onboardingOnly);
  const digest = vi.spyOn(browserApi, 'forgeItemsDigest').mockImplementation(fixture.forgeItemsDigest);
  const create = vi.spyOn(browserApi, 'createConversationRun'); // browser-only synthetic run, no Agent process
  const saveMode = vi.spyOn(browserApi, 'saveConversationRunMode');
  window.history.replaceState(null, '', '/chat/contexts');
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  dispose = async () => { await act(async () => root.unmount()); host.remove(); };
  await act(async () => root.render(<AppProviders><App /></AppProviders>));
  const box = (name: string, scope: ParentNode = host) => scope.querySelector<HTMLButtonElement>(`[role="checkbox"][aria-label="${i18n.t('contextManagement.skills.forgeSelect', { name })}"]`)!;
  const select = (name: string, scope: ParentNode = host) => act(async () => box(name, scope).click());
  const openDetails = async () => {
    await act(async () => host.querySelector<HTMLButtonElement>('[data-plugin-name] button[data-plugin-details]')!.click());
    return document.querySelector<HTMLElement>('[data-plugin-sheet]')!;
  };
  const tab = (label: string) => act(async () => { [...host.querySelectorAll('[role="tab"]')].find(el => el.textContent === label)!.dispatchEvent(new MouseEvent('mousedown', { bubbles:true, button:0 })); });
  await select('Reviewer');
  await tab(i18n.t('contextManagement.tabs.skills'));
  await select('Verify');
  await tab(i18n.t('contextManagement.skills.plugins.tab'));
  const packageBox = () => host.querySelector<HTMLButtonElement>('[data-plugin-name] [data-slot="forge-package-checkbox"]')!;
  if (branch === 'package') await act(async () => packageBox().click());
  const sheet = await openDetails();
  await select('Report', sheet);
  await act(async () => sheet.querySelector<HTMLButtonElement>('[data-plugin-done]')!.click());
  expect(document.querySelector('[data-plugin-sheet]')).toBeNull();
  expect(packageBox().getAttribute('aria-checked')).toBe('mixed');
  await act(async () => [...host.querySelectorAll('header button')].find(b => b.textContent === i18n.t('forge.entry.action'))!.click());
  expect(digest).toHaveBeenCalledExactlyOnceWith('default', expected);
  if (branch === 'unavailable') {
    expect(location.pathname).toBe('/chat/contexts/skills');
    expect(document.body.textContent).toContain(i18n.t('contextManagement.skills.forgeModeUnavailable'));
    expect(packageBox().getAttribute('aria-checked')).toBe('mixed');
    expect(box('Report', await openDetails()).getAttribute('aria-checked')).toBe('true');
    expect(create).not.toHaveBeenCalled();
  } else if (branch === 'direct' || branch === 'package') {
    expect(create).not.toHaveBeenCalled();
    expect(location.pathname).toBe('/chat');
    expect(input().value).toContain('Reviewer');
    if (branch === 'package') {
      expect(input().value).toContain('Release tools');
      expect(input().value).toContain(i18n.t('forge.itemsPrefill.kind.pluginPackage'));
      expect(input().value).toContain(i18n.t('plugin.assetCount', { count: 1 }));
      expect(input().value).not.toContain('Report');
    }
    const content = `${input().value}\nRun checks in parallel and clarify failures.`;
    await typeDraft(content);
    await act(async () => send().click());
    expect(create).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      projectId: 'default', content, runMode: 'direct',
      directConfig: expect.objectContaining({ agentType: directFixture.agentType }), forgeSourceItems: expected,
    }));
    expect(create.mock.calls[0][0].directConfig?.autoAccept).not.toBe(true);
    expect(location.pathname).toMatch(/^\/chat\/projects\/default\/tasks\//);
    expect(saveMode).not.toHaveBeenCalled();
  } else {
    expect(location.pathname).toBe('/chat');
    expect(input().value).toContain('Reviewer');
    expect(input().value).toContain(i18n.t('forge.itemsPrefill.kind.role'));
    expect(input().value).not.toContain('private');
    expect(quick().querySelector('[role="tab"][aria-selected="true"]')?.textContent).toBe(i18n.t('conversation.home.direct'));
    expect(send().disabled).toBe(true);
    expect(create).not.toHaveBeenCalled();
    if (branch === 'onboarding-only') {
      const codex = quick().querySelector('[role="tab"][aria-label="Codex"]')!;
      await act(async () => { codex.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })); });
      expect(codex.getAttribute('aria-selected')).toBe('true');
      expect(send().disabled).toBe(false);
      await act(async () => send().click());
      expect(create).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        projectId: 'default', runMode: 'direct', directConfig: expect.objectContaining({ agentType: 'codex-acp' }),
        forgeSourceItems: materialLocators,
      }));
      expect(create.mock.calls[0][0].directConfig?.modelId).toBeUndefined();
    }
  }
});

it('prefills from the selected branch in its own workspace and Direct mode, without choosing an agent or sending', async () => {
  const { digest, create } = await mount();
  digest.mockResolvedValue({ title: 'Plain', markdown: text });
  await act(async () => action('forge.entry.fromHere').click());
  expect(digest).toHaveBeenCalledExactlyOnceWith('ledger', 'plain', expect.objectContaining({
    taskUuid: 'ledger-plain-uuid', runId: 'run-001', roundId: 'round-001', nodeId: 'dev', attemptId: 'attempt-001', branchId: 'root', selected: { eventId: 'reply', eventSeq: 1 },
  }));
  expect(location.pathname).toBe('/chat');
  expect(input().value).toContain(text);
  expect.soft(quick().querySelector('[data-conversation-workspace-value]')?.textContent).toBe('账务中心');
  const selected = Array.from(quick().querySelectorAll('[role="tab"][aria-selected="true"]'), tab => tab.textContent);
  expect(selected).toEqual([i18n.t('conversation.home.direct')]);
  expect(send().disabled).toBe(true);
  await act(async () => { input().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
  expect(create).not.toHaveBeenCalled();
  await act(async () => action('conversation.composer.removeForgeBinding').click());
  expect(quick().querySelector('[role="tab"][aria-selected="true"]')?.textContent).toBe(i18n.t('conversation.home.workflow'));
  expect(input().value).toContain(text);
  expect(create).not.toHaveBeenCalled();
});

it('sends the exact selected reply locator used for the composer digest', async () => {
  const { digest, create } = await mount();
  digest.mockResolvedValue({ title: 'Plain', markdown: text });
  await act(async () => action('forge.entry.fromHere').click());
  const locator = digest.mock.calls[0][2];
  expect(locator?.selected).toEqual({ eventId: 'reply', eventSeq: 1 });
  const codex = quick().querySelector('[role="tab"][aria-label="Codex"]')!;
  await act(async () => { codex.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })); });
  await act(async () => send().click());
  expect(create).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    projectId: 'ledger', forgeSourceTaskId: 'plain', forgeSourceSession: locator,
  }));
});

it('does not overwrite an existing draft or carry its contents into a different workspace', async () => {
  const { digest, create } = await mount();
  await navigate('/chat');
  await typeDraft('Existing Atlas draft');
  await navigate(source);
  await act(async () => action('forge.entry.action').click());
  expect(document.body.textContent).toContain(i18n.t('acp.promptQueue.editDraftOccupied'));
  await navigate('/chat');
  expect(input().value).toBe('Existing Atlas draft');
  expect(digest).not.toHaveBeenCalled();
  expect(create).not.toHaveBeenCalled();
});

it('does not let a delayed digest hijack the draft edited after leaving the source run', async () => {
  const { digest, create } = await mount();
  let finish!: (value: { title: string; markdown: string }) => void;
  digest.mockImplementation(() => new Promise(resolve => { finish = resolve; }));
  await act(async () => { const button = action('forge.entry.action'); button.click(); button.click(); });
  await navigate('/chat');
  await typeDraft('Keep my current draft');
  await act(async () => finish({ title: 'Old source', markdown: text }));
  expect(input().value).toBe('Keep my current draft');
  expect(digest).toHaveBeenCalledTimes(1);
  expect(create).not.toHaveBeenCalled();
});
