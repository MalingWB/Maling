/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@/api', () => ({
  getProfiles: vi.fn(), getConversationWorkspaces: vi.fn(), listGlobalSkills: vi.fn(),
  listInstalledPlugins: vi.fn(), listProjectSkills: vi.fn(), importPluginAsset: vi.fn(),
  importProfilesFromFiles: vi.fn(),
}));
vi.mock('@/components/prompt-kit/markdown', () => ({
  Markdown: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

import { getProfiles, getConversationWorkspaces, listGlobalSkills, listProjectSkills, listInstalledPlugins } from '@/api';
import i18n from '@/i18n';
import { ContextManagementPage } from '@/pages/ContextManagementPage';
import { invalidatePluginInventory } from '@/lib/plugin-inventory-cache';
import type { InstalledPluginVm } from '@/types';
import { TooltipProvider } from '@/components/ui/tooltip';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

const role = { id: 'stored.role-id', name: 'Reviewer', scope: 'user' as const, isBuiltIn: false,
  summary: 'Review release readiness.', content: 'private definition', path: '/private/role', dynamicTemplate: false, createdAt: '', updatedAt: '' };
const ws = { projectId: 'p1', workspacePath: '/fixture/one', name: 'Fixture' };
const globalSkill = { name: 'Verify', assetId: 'skill-a', source: 'global' as const, description: 'Check the release checklist.',
  directoryPath: '/fixture', agentSource: '', syncedAgentTypes: [], loadWarnings: [] };

beforeEach(async () => {
  invalidatePluginInventory(null);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.mocked(getProfiles).mockResolvedValue({ profiles: [role] });
  vi.mocked(getConversationWorkspaces).mockResolvedValue([ws]);
  vi.mocked(listGlobalSkills).mockResolvedValue([globalSkill]);
  vi.mocked(listProjectSkills).mockResolvedValue([]);
  vi.mocked(listInstalledPlugins).mockResolvedValue([{
    pluginId: 'tools', providerId: 'workbuddy', provenance: 'desktop-registry', source: 'global',
    name: 'Tools', displayName: '', description: '', version: '',
    assets: [{ assetId: 'command-a', name: 'Publish', description: '', kind: 'command' as const, importable: false }],
  }]);
  await i18n.changeLanguage('zh-CN');
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  document.body.replaceChildren();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function mountPage(handoff: (items: unknown[], projectId: string) => Promise<boolean> = () => Promise.resolve(true), readOnly = false) {
  const onForgeItems = vi.fn(handoff);
  await act(async () => root.render(
    <TooltipProvider>
      {readOnly
        ? <ContextManagementPage key="forge" agentRegistry={null} onAgentRegistryChange={() => {}} />
        : <ContextManagementPage key="forge" agentRegistry={null} onAgentRegistryChange={() => {}} onForgeItems={onForgeItems} />}
    </TooltipProvider>,
  ));
  return onForgeItems;
}

/** 页头共享生成按钮（PageHeader.actions 槽位）。 */
const headerAction = () => host.querySelector<HTMLButtonElement>('header [data-slot="page-header-actions"] button, header button');
const selectBox = (name: string, scope: ParentNode = host) => scope.querySelector<HTMLButtonElement>(`[role="checkbox"][aria-label="${i18n.t('contextManagement.skills.forgeSelect', { name })}"]`);
async function openPluginDetails() {
  await act(async () => host.querySelector<HTMLButtonElement>('[data-plugin-name] button[data-plugin-details]')!.click());
  const sheets = document.querySelectorAll<HTMLElement>('[data-plugin-sheet]');
  expect(sheets).toHaveLength(1);
  return sheets[0];
}
async function closePluginDetails() {
  await act(async () => document.querySelector<HTMLButtonElement>('[data-plugin-sheet] [data-plugin-done]')!.click());
  expect(document.querySelector('[data-plugin-sheet]')).toBeNull();
}
const generateAction = () => [...host.querySelectorAll<HTMLButtonElement>('header button')]
  .find(b => b.textContent === i18n.t('forge.entry.action'))!;
async function activateTab(label: string) {
  const tab = [...host.querySelectorAll<HTMLElement>('[role="tab"]')].find(el => el.textContent === label)!;
  await act(async () => { tab.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })); });
}

describe('context management shared forge header action', () => {
  it('exposes one shared generate action in the page header, disabled with no selection', async () => {
    await mountPage();
    const action = [...host.querySelectorAll<HTMLButtonElement>('header button')]
      .find(b => b.textContent === i18n.t('forge.entry.action'));
    expect(action).toBeDefined();
    expect(action!.disabled).toBe(true);
    // 主按钮文案恒定，不带数量；数量只在“已选 N 项”摘要按钮上出现。
    expect(host.querySelector('[data-slot="forge-selection-summary"]')).toBeNull();
    // 局部 EntitySection 不再各放一颗生成按钮。
    const allGenerateButtons = [...host.querySelectorAll('button')].filter(b => b.textContent === i18n.t('forge.entry.action'));
    expect(allGenerateButtons.length).toBe(1);
  });

  it('shows the selected count on the summary chip and stays operable across tabs with one selection set', async () => {
    const handoff = await mountPage();
    await act(async () => selectBox(role.name)!.click());
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await act(async () => selectBox('Verify')!.click());
    await activateTab(i18n.t('contextManagement.skills.plugins.tab'));
    const sheet = await openPluginDetails();
    await act(async () => selectBox('Publish', sheet)!.click());
    await closePluginDetails();
    await activateTab(i18n.t('contextManagement.profileManagement'));
    // 主按钮恒为“生成工作流”，数量由摘要按钮单独表达。
    const action = [...host.querySelectorAll<HTMLButtonElement>('header button')]
      .find(b => b.textContent === i18n.t('forge.entry.action'))!;
    const summary = host.querySelector<HTMLButtonElement>('[data-slot="forge-selection-summary"]')!;
    expect(summary.textContent).toBe(i18n.t('contextManagement.skills.forgeSummaryCount', { count: 3 }));
    expect(action.disabled).toBe(false);
    await act(async () => action.click());
    expect(handoff).toHaveBeenCalledExactlyOnceWith([
      { catalog: 'profile', source: 'global', assetId: role.id },
      { catalog: 'skill', source: 'global', assetId: 'skill-a' },
      { catalog: 'plugin', source: 'global', assetId: 'command-a' },
    ], ws.projectId);
  });

  it('hides the shared action in a read-only experience', async () => {
    await mountPage(() => Promise.resolve(true), true);
    expect([...host.querySelectorAll('header button')].find(b => b.textContent === i18n.t('forge.entry.action'))).toBeUndefined();
  });
});

describe('context management selected materials list', () => {
  const openList = async () => {
    const summaryTrigger = host.querySelector<HTMLButtonElement>('[data-slot="forge-selection-summary"]');
    expect(summaryTrigger).not.toBeNull();
    await act(async () => summaryTrigger!.click());
    return document.querySelector('[data-slot="forge-selection-list"]');
  };

  it('lists name, kind and scope for every selected material across tabs', async () => {
    await mountPage();
    await act(async () => selectBox(role.name)!.click());
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await act(async () => selectBox('Verify')!.click());
    const list = await openList();
    expect(list).not.toBeNull();
    const rows = [...list!.querySelectorAll('[data-slot="forge-selection-row"]')];
    expect(rows.map(r => r.getAttribute('data-forge-key'))).toEqual([
      `profile:global:${role.id}`, 'skill:global:skill-a',
    ]);
    expect(rows[0].textContent).toContain('Reviewer');
    expect(rows[0].textContent).toContain(i18n.t('forge.itemsPrefill.kind.role'));
    expect(rows[0].textContent).toContain(i18n.t('forge.itemsPrefill.scope.global'));
    expect(rows[1].textContent).toContain('Verify');
    expect(rows[1].textContent).toContain(i18n.t('forge.itemsPrefill.kind.skill'));
  });

  it('bounds the actual scroll viewport, not just the popover wrapper', async () => {
    await mountPage();
    await act(async () => selectBox(role.name)!.click());
    const list = await openList();
    const scroll = list!.querySelector('[data-slot="scroll-area"]');
    expect(scroll?.querySelector(':scope > [data-slot="scroll-area-viewport"]')).not.toBeNull();
    expect(scroll?.className).toContain('[&>[data-slot=scroll-area-viewport]]:max-h-');
    expect(scroll?.className).toContain('--radix-popover-content-available-height');
  });

  it('removes a single item from the list, closing the popover and disabling the action when emptied', async () => {
    await mountPage();
    await act(async () => selectBox(role.name)!.click());
    const list = await openList();
    const remove = list!.querySelector<HTMLButtonElement>('[data-slot="forge-selection-remove"]')!;
    await act(async () => remove.click());
    // 摘要按钮随最后一项一起卸载，弹层关闭，不会在下一次选择时自动打开。
    expect(host.querySelector('[data-slot="forge-selection-summary"]')).toBeNull();
    expect(document.querySelector('[data-slot="forge-selection-list"]')).toBeNull();
    const action = [...host.querySelectorAll<HTMLButtonElement>('header button')]
      .find(b => b.textContent === i18n.t('forge.entry.action'))!;
    expect(action.disabled).toBe(true);
    expect(selectBox(role.name)?.getAttribute('aria-checked')).toBe('false');
  });

  it('clears every selection at once', async () => {
    await mountPage();
    await act(async () => selectBox(role.name)!.click());
    const list = await openList();
    const clear = list!.querySelector<HTMLButtonElement>('[data-slot="forge-selection-clear"]')!;
    await act(async () => clear.click());
    expect(host.querySelector('[data-slot="forge-selection-summary"]')).toBeNull();
    expect(selectBox(role.name)?.getAttribute('aria-checked')).toBe('false');
  });

  it('removes a project skill selection from the list even after the project scope changed', async () => {
    localStorage.setItem('gold-band:context-management:skill-project-workspace', ws.workspacePath);
    vi.mocked(listProjectSkills).mockResolvedValue([{ name: 'Project A', assetId: 'local-id', source: 'project' as const, description: '',
      directoryPath: ws.workspacePath, agentSource: '', syncedAgentTypes: [], loadWarnings: [] }]);
    await mountPage();
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await activateTab(i18n.t('contextManagement.skills.projectTab'));
    await act(async () => selectBox('Project A')!.click());
    const list = await openList();
    const rows = [...list!.querySelectorAll('[data-slot="forge-selection-row"]')];
    expect(rows.length).toBe(1);
    expect(rows[0].textContent).toContain(i18n.t('forge.itemsPrefill.scope.project'));
    const remove = list!.querySelector<HTMLButtonElement>('[data-slot="forge-selection-remove"]')!;
    await act(async () => remove.click());
    expect(host.querySelector('[data-slot="forge-selection-summary"]')).toBeNull();
    localStorage.clear();
  });

  it('refreshes the selected summary with the new name after a successful list read', async () => {
    await mountPage();
    await act(async () => selectBox(role.name)!.click());
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await act(async () => selectBox('Verify')!.click());
    // Skill 改名后成功重读（当前 skills 标签的刷新按钮）。
    vi.mocked(listGlobalSkills).mockResolvedValue([{ ...globalSkill, name: 'Renamed' }]);
    const refresh = () => host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('common.refresh')}"]`)!.click();
    await act(async () => refresh());
    // 角色改名后回到角色标签成功重读。
    vi.mocked(getProfiles).mockResolvedValue({ profiles: [{ ...role, name: 'Reviewer Pro' }] });
    await activateTab(i18n.t('contextManagement.profileManagement'));
    await act(async () => refresh());
    const list = await openList();
    const names = [...list!.querySelectorAll('[data-slot="forge-selection-row"]')].map(r => r.textContent);
    expect(names.some(n => n?.includes('Reviewer Pro'))).toBe(true);
    expect(names.some(n => n?.includes('Renamed'))).toBe(true);
    expect(names.some(n => n?.includes('Verify'))).toBe(false);
    expect(host.querySelector('[data-slot="forge-selection-summary"]')?.textContent).toBe(i18n.t('contextManagement.skills.forgeSummaryCount', { count: 2 }));
  });
});

describe('Plugin package selection', () => {
  const packageBox = () => host.querySelector<HTMLButtonElement>('[data-plugin-name="tools"] [data-slot="forge-package-checkbox"]');
  const sheetPackageBox = () => document.querySelector<HTMLButtonElement>('[data-plugin-sheet] [data-slot="forge-package-checkbox"]')!;
  const assetBox = (name: string) => selectBox(name, document.querySelector('[data-plugin-sheet]')!);
  const summary = () => host.querySelector<HTMLButtonElement>('[data-slot="forge-selection-summary"]');
  const plugin = (count: number): InstalledPluginVm => ({
    pluginId: 'bundle', providerId: 'workbuddy', provenance: 'desktop-registry', source: 'global',
    name: 'tools', displayName: 'Tools', description: '', version: '',
    assets: Array.from({ length: count }, (_, i) => ({ assetId: `cmd-${i}`, name: `Command ${i}`, kind: 'command', description: '', importable: false })),
  });
  const openPlugins = async () => {
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await activateTab(i18n.t('contextManagement.skills.plugins.tab'));
  };
  const refresh = () => act(async () => host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('common.refresh')}"]`)!.click());

  it.each([50, 100, 200])('absorbs selected children, preserves exclusions across tabs and submits one locator for %i assets', async count => {
    vi.mocked(listInstalledPlugins).mockResolvedValue([plugin(count)]);
    const handoff = await mountPage();
    await act(async () => selectBox(role.name)!.click());
    await openPlugins();
    expect(host.querySelectorAll('[data-plugin-name] [role="checkbox"]')).toHaveLength(1);
    expect(packageBox()?.getAttribute('aria-checked')).toBe('false');
    const sheet = await openPluginDetails();
    expect(sheet.querySelectorAll('li[data-plugin-asset]')).toHaveLength(20);
    await act(async () => assetBox('Command 0')!.click());
    expect(sheetPackageBox().getAttribute('aria-checked')).toBe('mixed');
    await act(async () => sheetPackageBox().click());
    expect(sheetPackageBox().getAttribute('aria-checked')).toBe('true');
    expect(assetBox('Command 1')?.getAttribute('aria-checked')).toBe('true');
    await act(async () => assetBox('Command 0')!.click());
    expect(sheetPackageBox().getAttribute('aria-checked')).toBe('mixed');
    await closePluginDetails();
    expect(packageBox()?.getAttribute('aria-checked')).toBe('mixed');
    expect(summary()?.textContent).toBe(i18n.t('contextManagement.skills.forgeSummaryCount', { count: 2 }));
    expect(listInstalledPlugins).toHaveBeenCalledTimes(1);
    await activateTab(i18n.t('contextManagement.profileManagement'));
    await openPlugins();
    expect(packageBox()?.getAttribute('aria-checked')).toBe('mixed');
    const reopened = await openPluginDetails();
    expect(assetBox('Command 0')?.getAttribute('aria-checked')).toBe('false');
    expect(assetBox('Command 1')?.getAttribute('aria-checked')).toBe('true');
    expect(reopened.querySelectorAll('li[data-plugin-asset]')).toHaveLength(20);
    await closePluginDetails();
    expect(listInstalledPlugins).toHaveBeenCalledTimes(1);
    await act(async () => summary()!.click());
    const row = document.querySelector('[data-forge-key="pluginPackage:global:bundle"]');
    expect(row?.textContent).toContain(i18n.t('plugin.packageSelection', { selected: count - 1, total: count }));
    expect(row?.textContent).not.toContain('Command');
    await act(async () => summary()!.click());
    await act(async () => generateAction().click());
    expect(handoff).toHaveBeenCalledExactlyOnceWith([
      { catalog: 'profile', source: 'global', assetId: role.id },
      { catalog: 'pluginPackage', source: 'global', pluginId: 'bundle', excludedAssetIds: ['cmd-0'] },
    ], ws.projectId);
    expect(summary()).toBeNull();
  });

  it('selects the entire package under search and kind filters and restores hidden selections on return', async () => {
    const bundle = plugin(40);
    bundle.assets.push(
      { assetId: 'release', name: 'Release command', kind: 'command', description: '', importable: false },
      { assetId: 'guide', name: 'Release guide', kind: 'skill', description: '', importable: true },
    );
    vi.mocked(listInstalledPlugins).mockResolvedValue([bundle]);
    const handoff = await mountPage();
    await openPlugins();
    const sheet = await openPluginDetails();
    const search = sheet.querySelector<HTMLInputElement>('[data-plugin-search]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, 'Release');
      search.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(sheet.querySelectorAll('li[data-plugin-asset]')).toHaveLength(2);
    await act(async () => sheet.querySelector<HTMLButtonElement>('button[data-plugin-filter="command"]')!.click());
    expect(sheet.querySelectorAll('li[data-plugin-asset]')).toHaveLength(1);
    expect(assetBox('Release command')?.getAttribute('aria-checked')).toBe('false');
    await act(async () => sheetPackageBox().click());
    expect(assetBox('Release command')?.getAttribute('aria-checked')).toBe('true');
    await closePluginDetails();
    expect(packageBox()?.getAttribute('aria-checked')).toBe('true');
    expect(summary()?.textContent).toBe(i18n.t('contextManagement.skills.forgeSummaryCount', { count: 1 }));

    await activateTab(i18n.t('contextManagement.skills.globalTab'));
    await activateTab(i18n.t('contextManagement.skills.plugins.tab'));
    expect(packageBox()?.getAttribute('aria-checked')).toBe('true');
    const reopened = await openPluginDetails();
    expect(reopened.querySelectorAll('li[data-plugin-asset]')).toHaveLength(20);
    expect(assetBox('Command 0')?.getAttribute('aria-checked')).toBe('true');
    await act(async () => reopened.querySelector<HTMLButtonElement>('[data-plugin-more]')!.click());
    expect(reopened.querySelectorAll('li[data-plugin-asset]')).toHaveLength(40);
    expect(assetBox('Command 39')?.getAttribute('aria-checked')).toBe('true');
    await act(async () => reopened.querySelector<HTMLButtonElement>('button[data-plugin-filter="skill"]')!.click());
    expect(assetBox('Release guide')?.getAttribute('aria-checked')).toBe('true');
    await closePluginDetails();
    expect(listInstalledPlugins).toHaveBeenCalledTimes(1);
    await act(async () => generateAction().click());
    expect(handoff).toHaveBeenCalledExactlyOnceWith([
      { catalog: 'pluginPackage', source: 'global', pluginId: bundle.pluginId, excludedAssetIds: [] },
    ], ws.projectId);
  });

  it('restores all, clears all, and removes a package when the last child is excluded', async () => {
    vi.mocked(listInstalledPlugins).mockResolvedValue([plugin(2)]);
    await mountPage(); await openPlugins();
    expect(packageBox()).not.toBeNull();
    await act(async () => packageBox()!.click());
    await openPluginDetails();
    expect(sheetPackageBox().getAttribute('aria-checked')).toBe('true');
    await act(async () => assetBox('Command 0')!.click());
    await act(async () => sheetPackageBox().click());
    expect(assetBox('Command 0')?.getAttribute('aria-checked')).toBe('true');
    await act(async () => sheetPackageBox().click());
    expect(summary()).toBeNull();
    await act(async () => sheetPackageBox().click());
    await act(async () => assetBox('Command 0')!.click());
    await act(async () => assetBox('Command 1')!.click());
    await closePluginDetails();
    expect(generateAction().disabled).toBe(true);
    expect(packageBox()?.getAttribute('aria-checked')).toBe('false');
  });

  it('keeps the last good selection on error but drops a package when the excluded ID goes stale', async () => {
    const bundle = plugin(3);
    vi.mocked(listInstalledPlugins).mockResolvedValue([bundle]);
    await mountPage(); await openPlugins();
    expect(packageBox()).not.toBeNull();
    await act(async () => packageBox()!.click());
    await openPluginDetails();
    await act(async () => assetBox('Command 0')!.click());
    await closePluginDetails();
    vi.mocked(listInstalledPlugins).mockRejectedValueOnce({ code: 'app.unexpected', params: {} });
    await refresh();
    expect(packageBox()?.getAttribute('aria-checked')).toBe('mixed');
    vi.mocked(listInstalledPlugins).mockResolvedValue([{ ...bundle, assets: bundle.assets.slice(1) }]);
    await refresh();
    expect(summary()).toBeNull();
    expect(host.textContent).toContain(i18n.t('plugin.packageUnavailable'));
  });

  it('keeps a refresh invalidation visible in the open drawer and clears it on the next selection', async () => {
    const bundle = plugin(3);
    vi.mocked(listInstalledPlugins).mockResolvedValue([bundle]);
    await mountPage(); await openPlugins();
    await act(async () => packageBox()!.click());
    const sheet = await openPluginDetails();
    await act(async () => assetBox('Command 0')!.click());
    vi.mocked(listInstalledPlugins).mockResolvedValue([{ ...bundle, assets: bundle.assets.slice(1) }]);
    await act(async () => sheet.querySelector<HTMLButtonElement>('[data-plugin-refresh]')!.click());
    expect(summary()).toBeNull();
    expect(sheet.querySelector('[role="alert"]')?.textContent).toBe(i18n.t('plugin.packageUnavailable'));
    await act(async () => sheetPackageBox().click());
    expect(sheet.querySelector('[role="alert"]')).toBeNull();
  });

  it('does not guess a scope on workspace failure, then clears the error and scans once on retry', async () => {
    vi.mocked(getConversationWorkspaces).mockRejectedValueOnce(new Error('workspace-unavailable'));
    vi.mocked(listInstalledPlugins).mockResolvedValue([plugin(2)]);
    await mountPage(); await openPlugins();
    expect(listInstalledPlugins).not.toHaveBeenCalled();
    expect(host.textContent).toContain('workspace-unavailable');
    await act(async () => [...host.querySelectorAll('button')].find(b => b.textContent === i18n.t('common.retry'))!.click());
    expect(listInstalledPlugins).toHaveBeenCalledExactlyOnceWith(null);
    expect(packageBox()).not.toBeNull();
    expect(host.textContent).not.toContain('workspace-unavailable');
  });

  it('waits for the remembered project before the first scan instead of reading global inventory first', async () => {
    localStorage.setItem('gold-band:context-management:skill-project-workspace', ws.workspacePath);
    let workspace!: (v: typeof ws[]) => void;
    vi.mocked(getConversationWorkspaces).mockImplementationOnce(() => new Promise(resolve => { workspace = resolve; }));
    vi.mocked(listInstalledPlugins).mockResolvedValue([{ ...plugin(2), source: 'project' }]);
    const handoff = await mountPage(); await openPlugins();
    expect(listInstalledPlugins).not.toHaveBeenCalled();
    expect(host.textContent).toContain(i18n.t('contextManagement.skills.plugins.loading'));
    await act(async () => workspace([ws]));
    expect(listInstalledPlugins).toHaveBeenCalledExactlyOnceWith(ws.projectId);
    await act(async () => packageBox()!.click());
    await act(async () => generateAction().click());
    expect(handoff).toHaveBeenCalledExactlyOnceWith([{ catalog: 'pluginPackage', source: 'project', pluginId: 'bundle', excludedAssetIds: [] }], ws.projectId);
    localStorage.clear();
  });
});

/** 生成点击与读取交错。稳定 locator 的展示刷新不得吞掉点击；实际失效必须给用户可感知的原因。 */
describe('context management generate click racing a slower read', () => {
  const projectSkill = { name: 'Project A', assetId: 'local-id', source: 'project' as const, description: '',
    directoryPath: '/fixture/one', agentSource: '', syncedAgentTypes: [], loadWarnings: [] };
  const refresh = () => host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('common.refresh')}"]`)!.click();
  const visibleError = () => [...host.querySelectorAll('[role="alert"], .text-destructive')].map(el => el.textContent).join('\n');

  it('continues a pending Generate click when a name-only reread swaps the selection Map', async () => {
    const handoff = await mountPage();
    await act(async () => selectBox(role.name)!.click());
    // 同 ID 改名：canonical locator 不变，仅展示字段刷新（pruneForgeSelection 返回新 Map）。
    let rename!: (v: Awaited<ReturnType<typeof getProfiles>>) => void;
    let workspace!: (v: Awaited<ReturnType<typeof getConversationWorkspaces>>) => void;
    vi.mocked(getProfiles).mockImplementationOnce(() => new Promise(resolve => { rename = resolve; }));
    vi.mocked(getConversationWorkspaces).mockImplementationOnce(() => new Promise(resolve => { workspace = resolve; }));
    await act(async () => refresh());
    expect(typeof rename).toBe('function');
    await act(async () => generateAction().click());
    expect(typeof workspace).toBe('function');
    expect(generateAction().disabled).toBe(true);
    await act(async () => rename({ profiles: [{ ...role, name: 'Renamed same ID' }] }));
    expect(selectBox('Renamed same ID')?.getAttribute('aria-checked')).toBe('true');
    await act(async () => workspace([ws]));
    // 语义选择未变：挂起的点击按原 locator 继续，handoff 成功后选择清空。
    expect(handoff).toHaveBeenCalledExactlyOnceWith([{ catalog: 'profile', source: 'global', assetId: role.id }], ws.projectId);
    expect(host.querySelector('[data-slot="forge-selection-summary"]')).toBeNull();
    expect(generateAction().disabled).toBe(true);
  });

  it('drops a stale click whose selected material disappeared from the pending scope, with a visible reason', async () => {
    localStorage.setItem('gold-band:context-management:skill-project-workspace', ws.workspacePath);
    vi.mocked(listProjectSkills).mockResolvedValue([projectSkill]);
    const handoff = await mountPage(() => Promise.resolve(true));
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await activateTab(i18n.t('contextManagement.skills.projectTab'));
    await act(async () => selectBox(projectSkill.name)!.click());
    let workspace!: (v: Awaited<ReturnType<typeof getConversationWorkspaces>>) => void;
    let skillsGone!: (v: Awaited<ReturnType<typeof listProjectSkills>>) => void;
    vi.mocked(getConversationWorkspaces).mockImplementationOnce(() => new Promise(resolve => { workspace = resolve; }));
    vi.mocked(listProjectSkills).mockImplementationOnce(() => new Promise(resolve => { skillsGone = resolve; }));
    await act(async () => generateAction().click());
    expect(typeof workspace).toBe('function');
    // 生成等待期间，项目 Skill 列表重读：素材在文件系统上消失，prune 移除点击时的选择。
    await act(async () => refresh());
    await act(async () => skillsGone([]));
    await act(async () => workspace([ws]));
    expect(handoff).not.toHaveBeenCalled();
    // 不静默：界面向用户说明这次点击为什么没有生成，且按钮恢复可再次触发。
    expect(visibleError()).toContain(i18n.t('contextManagement.skills.forgeSelectionChanged'));
    expect(host.querySelector('[data-slot="forge-selection-summary"]')).toBeNull();
    expect(generateAction().disabled).toBe(true);
    localStorage.removeItem('gold-band:context-management:skill-project-workspace');
  });

  it('rejects a stale project-bound click when the owning project disappeared from the workspace read', async () => {
    localStorage.setItem('gold-band:context-management:skill-project-workspace', ws.workspacePath);
    vi.mocked(listProjectSkills).mockResolvedValue([projectSkill]);
    const handoff = await mountPage(() => Promise.resolve(true));
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await activateTab(i18n.t('contextManagement.skills.projectTab'));
    await act(async () => selectBox(projectSkill.name)!.click());
    const other = { projectId: 'p2', workspacePath: '/fixture/two', name: 'Other' };
    let workspace!: (v: Awaited<ReturnType<typeof getConversationWorkspaces>>) => void;
    vi.mocked(getConversationWorkspaces).mockImplementationOnce(() => new Promise(resolve => { workspace = resolve; }));
    await act(async () => generateAction().click());
    expect(typeof workspace).toBe('function');
    // 挂靠项目在读取返回时已不存在：会话不能静默改挂其他项目。
    await act(async () => workspace([other]));
    expect(handoff).not.toHaveBeenCalled();
    expect(visibleError()).toContain(i18n.t('contextManagement.skills.forgeProjectUnavailable'));
    localStorage.removeItem('gold-band:context-management:skill-project-workspace');
  });
});
