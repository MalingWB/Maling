/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@/api', () => ({
  getProfiles: vi.fn(), getConversationWorkspaces: vi.fn(), listSkills: vi.fn(), listGlobalSkills: vi.fn(),
  listInstalledPlugins: vi.fn(), listProjectSkills: vi.fn(), importPluginAsset: vi.fn(),
  importProfilesFromFiles: vi.fn(),
}));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('@/components/prompt-kit/markdown', () => ({
  Markdown: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

import { open } from '@tauri-apps/plugin-dialog';
import { getProfiles, importProfilesFromFiles, getConversationWorkspaces, listSkills, listGlobalSkills, listProjectSkills, listInstalledPlugins, importPluginAsset } from '@/api';
import i18n from '@/i18n';
import { ContextManagementPage } from '@/pages/ContextManagementPage';
import { invalidatePluginInventory } from '@/lib/plugin-inventory-cache';
import { TooltipProvider } from '@/components/ui/tooltip';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  invalidatePluginInventory(null);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.mocked(getProfiles).mockResolvedValue({ profiles: [] });
  vi.mocked(open).mockResolvedValue(null);
  await i18n.changeLanguage('zh-CN');
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => root.render(
    <TooltipProvider>
      <ContextManagementPage agentRegistry={null} onAgentRegistryChange={() => {}} />
    </TooltipProvider>,
  ));
});

afterEach(async () => {
  await act(async () => root.unmount());
  document.body.replaceChildren();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function activateTab(label: string) {
  const tab = [...host.querySelectorAll<HTMLElement>('[role="tab"]')].find(el => el.textContent === label)!;
  await act(async () => { tab.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })); });
}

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

async function typeSearch(search: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, value);
    search.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

it('opens the global Skill list without querying the current or selected project', async () => {
  vi.mocked(getConversationWorkspaces).mockResolvedValue([]);
  vi.mocked(listGlobalSkills).mockResolvedValue([]);
  vi.mocked(listSkills).mockResolvedValue({ global: [], project: [] });
  await activateTab(i18n.t('contextManagement.tabs.skills'));
  expect(listGlobalSkills).toHaveBeenCalledTimes(1);
  expect(listSkills).not.toHaveBeenCalled();
  expect(listProjectSkills).not.toHaveBeenCalled();
});

it('renders the cached inventory on the first Plugin commit after leaving its tab or page', async () => {
  const benchmark = !!process.env.PLUGIN_INVENTORY_TIMING;
  const inventory = Array.from({ length: benchmark ? 39 : 2 }, (_, i) => ({
    pluginId: `plugin-${i}`, name: `Tools ${i}`, displayName: '', description: '', version: '',
    providerId: 'workbuddy', provenance: 'desktop-registry' as const, source: 'global' as const,
    assets: [{ assetId: `asset-${i}`, kind: 'command' as const, name: 'Publish', description: '', importable: false }],
  }));
  vi.mocked(getConversationWorkspaces).mockResolvedValue([]);
  vi.mocked(listGlobalSkills).mockResolvedValue([]);
  vi.mocked(listInstalledPlugins).mockImplementation(async () => {
    // Opt-in simulated IPC latency for the Profiler timeline; no wall-clock assertions.
    if (benchmark) await new Promise(resolve => setTimeout(resolve, 120));
    return inventory;
  });
  const samples: { scans: number; loading: boolean; visibleMs: number }[] = [];
  let start = 0;
  const openPage = async (key: string) => {
    await act(async () => root.render(<TooltipProvider>
      <React.Profiler id="inventory" onRender={() => {
        if (!start) return;
        const sample = samples.at(-1)!;
        if (host.textContent?.includes(i18n.t('contextManagement.skills.plugins.loading'))) sample.loading = true;
        if (host.querySelector('[data-plugin-name]') && !sample.visibleMs) sample.visibleMs = performance.now() - start;
      }}>
        <ContextManagementPage key={key} agentRegistry={null} onAgentRegistryChange={() => {}} initialTab="skills" />
      </React.Profiler>
    </TooltipProvider>));
  };
  const openPlugins = async () => {
    const sample = { scans: 0, loading: false, visibleMs: 0 };
    samples.push(sample);
    start = performance.now();
    await activateTab(i18n.t('contextManagement.skills.plugins.tab'));
    const scan = vi.mocked(listInstalledPlugins).mock.results.at(-1)?.value;
    await act(async () => { await scan; });
    start = 0;
    sample.scans = vi.mocked(listInstalledPlugins).mock.calls.length;
    expect(host.querySelectorAll('[data-plugin-name]')).toHaveLength(inventory.length);
  };
  await openPage('first');
  expect(listInstalledPlugins).not.toHaveBeenCalled();
  await openPlugins();
  await activateTab(i18n.t('contextManagement.skills.globalTab'));
  await openPlugins();
  await openPage('second');
  await openPlugins();
  if (benchmark) console.info('Plugin inventory: cold / tab / page', samples);
  expect(samples.map(({ scans, loading }) => [scans, loading])).toEqual([[1, true], [1, false], [1, false]]);
});

it('keeps the Plugin sheet, search, selection and scroll position during manual refresh', async () => {
  const plugin = {
    pluginId: 'tools', name: 'Tools', displayName: '', description: '', version: '1.0',
    providerId: 'workbuddy', provenance: 'desktop-registry' as const, source: 'global' as const,
    assets: Array.from({ length: 30 }, (_, i) => ({ assetId: `asset-${i}`, kind: 'command' as const, name: `Publish ${i}`, description: '', importable: false })),
  };
  vi.mocked(getConversationWorkspaces).mockResolvedValue([]);
  vi.mocked(listGlobalSkills).mockResolvedValue([]);
  let finish!: () => void;
  const gate = new Promise<void>(resolve => { finish = resolve; });
  vi.mocked(listInstalledPlugins).mockResolvedValueOnce([plugin])
    .mockImplementationOnce(async () => { await gate; return [{ ...plugin, version: '2.0' }]; });
  await act(async () => root.render(<TooltipProvider>
    <ContextManagementPage key="refresh" agentRegistry={null} onAgentRegistryChange={() => {}} initialTab="skills" onForgeItems={vi.fn()} />
  </TooltipProvider>));
  await activateTab(i18n.t('contextManagement.skills.plugins.tab'));
  const card = host.querySelector<HTMLElement>('[data-plugin-name]')!;
  const sheet = await openPluginDetails();
  const search = sheet.querySelector<HTMLInputElement>('[data-plugin-search]')!;
  await typeSearch(search, 'Publish 1');
  const viewport = sheet.querySelector<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
  const selectedAsset = () => sheet.querySelector<HTMLButtonElement>(`li[data-plugin-asset] [role="checkbox"][aria-label="${i18n.t('contextManagement.skills.forgeSelect', { name: 'Publish 19' })}"]`)!;
  const choice = selectedAsset();
  await act(async () => choice.click());
  await act(async () => search.focus());
  expect(document.activeElement).toBe(search);
  viewport.scrollTop = 175;
  expect(listInstalledPlugins).toHaveBeenCalledTimes(1);
  const refresh = host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('common.refresh')}"]`)!;
  await act(async () => refresh.click());
  const checkView = () => {
    expect(host.querySelector('[data-plugin-name]')).toBe(card);
    expect(document.querySelector('[data-plugin-sheet]')).toBe(sheet);
    expect(sheet.querySelector('[data-plugin-search]')).toBe(search);
    expect(document.activeElement).toBe(search);
    expect(search.value).toBe('Publish 1');
    expect(sheet.querySelector('[data-slot="scroll-area-viewport"]')).toBe(viewport);
    expect(viewport.scrollTop).toBe(175);
    expect(sheet.querySelectorAll('li[data-plugin-asset]')).toHaveLength(11);
    expect(selectedAsset()).toBe(choice);
    expect(choice.getAttribute('aria-checked')).toBe('true');
    expect(listInstalledPlugins).toHaveBeenCalledTimes(2);
  };
  expect(refresh.disabled).toBe(true);
  checkView();
  await act(async () => finish());
  expect(refresh.disabled).toBe(false);
  expect(card.textContent).toContain('2.0');
  checkView();
  await closePluginDetails();
  expect(card.querySelector('[data-slot="forge-package-checkbox"]')?.getAttribute('aria-checked')).toBe('mixed');
  await activateTab(i18n.t('contextManagement.skills.globalTab'));
  await activateTab(i18n.t('contextManagement.skills.plugins.tab'));
  expect(listInstalledPlugins).toHaveBeenCalledTimes(2);
  expect(host.querySelector('[data-plugin-name]')?.textContent).toContain('2.0');
});

describe('plugin imports from standalone context management', () => {
  it.each(['skill', 'agent'] as const)('refreshes only the %s destination when the user returns', async (kind) => {
    vi.mocked(getConversationWorkspaces).mockResolvedValue([]);
    vi.mocked(listInstalledPlugins).mockResolvedValue([{ pluginId: 'tools', providerId: 'workbuddy', provenance: 'manual-directory', source: 'global', name: 'Tools', displayName: 'Tools', description: '', version: '', assets: [{ assetId: 'fixture', name: 'Fixture', description: '', kind, importable: true }] }]);
    vi.mocked(listGlobalSkills).mockResolvedValue([]);
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await activateTab(i18n.t('contextManagement.skills.plugins.tab'));
    const sheet = await openPluginDetails();
    const importButton = [...sheet.querySelectorAll<HTMLButtonElement>('li[data-plugin-asset] button')].find(b => b.textContent === i18n.t(kind === 'skill' ? 'plugin.importSkill' : 'plugin.importRole'))!;
    await act(async () => importButton.click());
    expect(importPluginAsset).not.toHaveBeenCalled();
    const confirm = [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find(b => b.textContent === i18n.t('common.confirm'))!;
    await act(async () => { confirm.click(); confirm.click(); });
    expect(importPluginAsset).toHaveBeenCalledExactlyOnceWith({ projectId: null, assetId: 'fixture' });
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    await closePluginDetails();
    expect(listGlobalSkills).toHaveBeenCalledTimes(1); expect(getProfiles).toHaveBeenCalledTimes(1);
    await activateTab(i18n.t('contextManagement.skills.globalTab'));
    expect(listGlobalSkills).toHaveBeenCalledTimes(kind === 'skill' ? 2 : 1);
    await activateTab(i18n.t('contextManagement.profileManagement'));
    expect(getProfiles).toHaveBeenCalledTimes(kind === 'agent' ? 2 : 1);
    expect(listProjectSkills).not.toHaveBeenCalled(); expect(listInstalledPlugins).toHaveBeenCalledTimes(1);
  });
});

describe('shared Forge materials', () => {
  const role = { id: 'stored.role-id', name: 'Reviewer', scope: 'user' as const, isBuiltIn: false,
    summary: '', content: 'private definition', path: '/private/role', dynamicTemplate: false, createdAt: '', updatedAt: '' };
  const ws = { projectId: 'p1', workspacePath: '/fixture/one', name: 'Fixture' };
  const box = (name: string, scope: ParentNode = host) => scope.querySelector<HTMLButtonElement>(`[role="checkbox"][aria-label="${i18n.t('contextManagement.skills.forgeSelect', { name })}"]`);
  const generate = () => host.querySelector<HTMLButtonElement>('[data-slot="forge-selection-action"] button:not([data-slot="forge-selection-summary"])')!;
  async function mountForge(extraProfiles: Awaited<ReturnType<typeof getProfiles>>['profiles'] = []) {
    vi.mocked(getProfiles).mockResolvedValue({ profiles: [role, ...extraProfiles] });
    const handoff = vi.fn().mockResolvedValue(true);
    await act(async () => root.render(<TooltipProvider><ContextManagementPage key="forge" agentRegistry={null} onAgentRegistryChange={() => {}} onForgeItems={handoff} /></TooltipProvider>));
    expect(box(role.name)).not.toBeNull();
    await act(async () => box(role.name)!.click());
    return handoff;
  }
  it('loads anchor projects only on Role action; a failed handoff keeps selection and a successful retry clears it', async () => {
    vi.mocked(getConversationWorkspaces).mockResolvedValue([ws]);
    const handoff = await mountForge();
    expect(getConversationWorkspaces).not.toHaveBeenCalled();
    expect(listSkills).not.toHaveBeenCalled();
    handoff.mockResolvedValueOnce(false);
    await act(async () => generate().click());
    expect(handoff).toHaveBeenCalledExactlyOnceWith([{ catalog: 'profile', source: 'global', assetId: role.id }], ws.projectId);
    expect(box(role.name)?.getAttribute('aria-checked')).toBe('true');
    await act(async () => generate().click());
    expect(generate().disabled).toBe(true);
  });
  it('sends a built-in Role by its stored ID, never its display name, body or permissions', async () => {
    vi.mocked(getConversationWorkspaces).mockResolvedValue([ws]);
    const handoff = await mountForge([{ ...role, scope: 'built-in', isBuiltIn: true, id: 'sys.reviewer' }]);
    await act(async () => box(role.name)!.click());
    await activateTab(i18n.t('contextManagement.builtInSectionTitle'));
    await act(async () => box(role.name)!.click());
    await act(async () => generate().click());
    expect(handoff).toHaveBeenCalledExactlyOnceWith([{ catalog: 'profile', source: 'built-in', assetId: 'sys.reviewer' }], ws.projectId);
  });
  it('enforces the combined material cap without dropping any previous choices', async () => {
    const extra = Array.from({ length: 32 }, (_, i) => ({ ...role, id: `extra-${i}`, name: `Extra ${i}` }));
    const handoff = await mountForge(extra);
    await act(async () => { for (const r of extra.slice(0, 31)) box(r.name)!.click(); });
    await act(async () => box(extra[31].name)!.click());
    expect(generate().disabled).toBe(false);
    expect(host.textContent).toContain(i18n.t('contextManagement.skills.forgeLimit', {count:32}));
    expect(box(extra[31].name)?.getAttribute('aria-checked')).toBe('false');
    expect(handoff).not.toHaveBeenCalled();
  });
  it('does not substitute a different project or clear roles when project lookup fails or returns no projects', async () => {
    vi.mocked(getConversationWorkspaces).mockRejectedValueOnce({ code: 'app.unexpected', params: {} }).mockResolvedValueOnce([]);
    const handoff = await mountForge();
    await act(async () => generate().click());
    expect(generate().disabled).toBe(false);
    await act(async () => generate().click());
    expect(host.textContent).toContain(i18n.t('contextManagement.skills.forgeProjectUnavailable'));
    expect(generate().disabled).toBe(false);
    expect(handoff).not.toHaveBeenCalled();
  });
  it('asks for an anchor for global material and rejects a remembered choice that disappears before confirmation', async () => {
    const two = { projectId: 'p2', workspacePath: '/fixture/two', name: 'Two' };
    localStorage.setItem('gold-band:context-management:skill-project-workspace', two.workspacePath);
    vi.mocked(getConversationWorkspaces).mockResolvedValueOnce([ws, two]).mockResolvedValueOnce([ws]);
    const handoff = await mountForge();
    await act(async () => generate().click());
    const dialog = document.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain(two.name);
    await act(async () => [...dialog.querySelectorAll('button')].find(b => b.textContent === i18n.t('contextManagement.skills.forgeAnchorConfirm'))!.click());
    expect(handoff).not.toHaveBeenCalled();
    expect(host.textContent).toContain(i18n.t('contextManagement.skills.forgeProjectUnavailable'));
    expect(generate().disabled).toBe(false);
    localStorage.clear();
  });
  it('reconciles against complete successful profile reads, never against search or failed refresh', async () => {
    await mountForge();
    const search = host.querySelector<HTMLInputElement>('input')!;
    await typeSearch(search, 'not a match');
    expect(box(role.name)).toBeNull();
    expect(generate().disabled).toBe(false);
    const refresh = () => host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('common.refresh')}"]`)!.click();
    vi.mocked(getProfiles).mockRejectedValueOnce({ code:'app.unexpected', params:{} }).mockResolvedValueOnce({ profiles:[] });
    await act(async () => refresh());
    expect(generate().disabled).toBe(false);
    await act(async () => refresh());
    expect(generate().disabled).toBe(true);
  });
  it('keeps global Role/Skill/Plugin choices across tab changes and a remembered project', async () => {
    localStorage.setItem('gold-band:context-management:skill-project-workspace', ws.workspacePath);
    const two = { projectId: 'p2', workspacePath: '/fixture/two', name: 'Two' };
    vi.mocked(getConversationWorkspaces).mockResolvedValue([ws, two]);
    vi.mocked(listProjectSkills).mockImplementation(async path => [{ name: path === ws.workspacePath ? 'Project A' : 'Project B', assetId: 'local-id', source: 'project', description: '', directoryPath: path, agentSource: '', syncedAgentTypes: [], loadWarnings: [] }]);
    vi.mocked(listGlobalSkills).mockResolvedValue([{ name: 'Audit', assetId: 'skill-a', source: 'global', description: '', directoryPath: '/fixture', agentSource: '', syncedAgentTypes: [], loadWarnings: [] }]);
    vi.mocked(listInstalledPlugins).mockResolvedValue([{ pluginId: 'tools', providerId: 'workbuddy', provenance: 'manual-directory', source: 'global', name: 'Tools', displayName: '', description: '', version: '', assets: [{ assetId: 'command-a', name: 'Publish', description: '', kind: 'command', importable: false }] }]);
    const handoff = await mountForge();
    await activateTab(i18n.t('contextManagement.tabs.skills'));
    await act(async () => box('Audit')!.click());
    await activateTab(i18n.t('contextManagement.skills.plugins.tab'));
    const sheet = await openPluginDetails();
    await act(async () => box('Publish', sheet)!.click());
    await closePluginDetails();
    await activateTab(i18n.t('contextManagement.skills.projectTab'));
    await act(async () => box('Project A')!.click());
    expect(generate().disabled).toBe(false);
    HTMLElement.prototype.scrollIntoView ??= () => {};
    await act(async () => { host.querySelector(`[role="combobox"][aria-label="${i18n.t('contextManagement.scope')}"]`)!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
    await act(async () => [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(el => el.textContent === two.name)!.click());
    expect(box('Project A')).toBeNull();
    expect(box('Project B')?.getAttribute('aria-checked')).toBe('false');
    expect(generate().disabled).toBe(false);
    await activateTab(i18n.t('contextManagement.profileManagement'));
    await act(async () => generate().click());
    const dialog = document.querySelector('[role="dialog"]')!;
    await act(async () => [...dialog.querySelectorAll('button')].find(b => b.textContent === i18n.t('contextManagement.skills.forgeAnchorConfirm'))!.click());
    expect(handoff).toHaveBeenCalledExactlyOnceWith([{catalog:'profile',source:'global',assetId:role.id}, {catalog:'skill',source:'global',assetId:'skill-a'}, {catalog:'plugin',source:'global',assetId:'command-a'}], two.projectId);
    localStorage.clear();
  });
});

async function pickImportFiles() {
  const importButton = Array.from(host.querySelectorAll('button')).find(
    (button) => button.textContent === i18n.t('contextManagement.importProfile'),
  );
  expect(importButton).toBeDefined();
  await act(async () => importButton!.click());

  const trigger = document.querySelector<HTMLButtonElement>(
    '[data-slot="profile-import-settings-sheet"] button[aria-haspopup="menu"]',
  );
  expect(trigger).not.toBeNull();
  await act(async () => trigger!.dispatchEvent(
    new MouseEvent('pointerdown', { bubbles: true, button: 0 }),
  ));

  const menuItem = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
    (item) => item.textContent === i18n.t('contextManagement.importPickFiles'),
  );
  expect(menuItem).toBeDefined();
  await act(async () => menuItem!.click());
}

describe('profile file import', () => {
  it('offers only .md files and keeps settings open when selection is cancelled', async () => {
    await pickImportFiles();

    expect(open).toHaveBeenCalledExactlyOnceWith({
      multiple: true,
      filters: [{ name: 'Markdown', extensions: ['md'] }],
      title: i18n.t('contextManagement.importPickFilesTitle'),
    });
    expect(importProfilesFromFiles).not.toHaveBeenCalled();
    expect(document.querySelector('[data-slot="profile-import-settings-sheet"]')).not.toBeNull();
  });

  it.each([
    { label: 'a single file', selected: 'C:/roles/developer.md', filePaths: ['C:/roles/developer.md'] },
    {
      label: 'multiple files',
      selected: ['C:/roles/developer.md', 'C:/roles/reviewer.MD'],
      filePaths: ['C:/roles/developer.md', 'C:/roles/reviewer.MD'],
    },
  ])('passes $label to the import API and shows the result', async ({ selected, filePaths }) => {
    vi.mocked(open).mockResolvedValue(selected);
    vi.mocked(importProfilesFromFiles).mockResolvedValue({
      totalScanned: filePaths.length,
      imported: filePaths.map((sourcePath, index) => ({
        sourcePath,
        status: 'imported',
        name: `Imported role ${index + 1}`,
        fallbacks: [],
        importedId: `imported-${index + 1}`,
        error: null,
      })),
      failed: [],
      truncated: false,
    });

    await pickImportFiles();

    expect(importProfilesFromFiles).toHaveBeenCalledExactlyOnceWith(filePaths, false);
    const result = document.querySelector('[data-slot="profile-import-result-sheet"]');
    expect(result).not.toBeNull();
    for (const sourcePath of filePaths) expect(result!.textContent).toContain(sourcePath);
  });
});
