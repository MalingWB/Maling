/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@/api', () => ({
  getProfiles: vi.fn(), getConversationWorkspaces: vi.fn(), listSkills: vi.fn(),
  listInstalledPlugins: vi.fn(), listProjectSkills: vi.fn(), importPluginAsset: vi.fn(),
  importProfilesFromFiles: vi.fn(),
}));
vi.mock('@/components/prompt-kit/markdown', () => ({
  Markdown: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

import { getProfiles, getConversationWorkspaces, listSkills, listProjectSkills, listInstalledPlugins } from '@/api';
import i18n from '@/i18n';
import { ContextManagementPage } from '@/pages/ContextManagementPage';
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
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.mocked(getProfiles).mockResolvedValue({ profiles: [role] });
  vi.mocked(getConversationWorkspaces).mockResolvedValue([ws]);
  vi.mocked(listSkills).mockResolvedValue({ global: [globalSkill], project: [] });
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
const selectBox = (name: string) => host.querySelector<HTMLButtonElement>(`[role="checkbox"][aria-label="${i18n.t('contextManagement.skills.forgeSelect', { name })}"]`);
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
    await activateTab('Plugin');
    await act(async () => selectBox('Publish')!.click());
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
    vi.mocked(listSkills).mockResolvedValue({ global: [{ ...globalSkill, name: 'Renamed' }], project: [] });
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
