/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const listInstalledPluginsMock = vi.fn();
const importPluginAssetMock = vi.fn();
const selectWorkBuddySourceMock = vi.fn();
const forgetWorkBuddySourceMock = vi.fn();
vi.mock('@/api', () => ({
  selectWorkBuddySource: (...args: unknown[]) => selectWorkBuddySourceMock(...args),
  forgetWorkBuddySource: (...args: unknown[]) => forgetWorkBuddySourceMock(...args),
  importPluginAsset: (...args: unknown[]) => importPluginAssetMock(...args),
  listInstalledPlugins: (...args: unknown[]) => listInstalledPluginsMock(...args),
}));

import { PluginForgeAssets } from '@/components/PluginForgeAssets';
import { invalidatePluginInventory } from '@/lib/plugin-inventory-cache';
import type { InstalledPluginVm } from '@/types';
import { toggleForgeSelection, type ForgeSelectionEntry } from '@/lib/forge-items';
import i18n from '@/i18n';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

/**
 * Plugin 页签(工作流铸造入口 C):只在页签激活时扫描已安装的 Claude Code plugin,
 * 把 skill / command / agent 作为可勾选的铸造素材。加载、空、失败三种状态可区分;
 * 同一时刻只有一个扫描,迟到响应不覆盖新结果。
 */
const deployTools: InstalledPluginVm = {
  providerId: 'claude-acp', provenance: 'host-inventory',
  name: 'deploy-tools',
  displayName: 'Deploy Tools',
  description: 'Deployment tooling',
  version: '1.2.0',
  pluginId: 'fixture-install',
  source: 'global',
  assets: [
    { importable: true, kind: 'skill', name: 'deploy', description: 'Run a deployment', assetId: 'fixture-deploy' },
    { importable: false, kind: 'command', name: 'release', description: 'Cut a release', assetId: 'fixture-release.md' },
    { importable: true, kind: 'agent', name: 'reviewer', description: '', assetId: 'fixture-reviewer.md' },
  ],
};
const solo: InstalledPluginVm = {
  providerId: 'claude-acp', provenance: 'host-inventory',
  name: 'solo',
  displayName: 'Solo',
  description: '',
  version: '',
  pluginId: 'fixture-solo',
  source: 'project',
  assets: [],
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function until(condition: () => boolean, rounds = 20) {
  for (let round = 0; round < rounds; round += 1) {
    if (condition()) return;
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
  if (!condition()) throw new Error('condition not reached');
}

const checkboxes = (host: HTMLElement) => [...host.querySelectorAll<HTMLElement>('[role="checkbox"]')];

describe('PluginForgeAssets', () => {
  let host: HTMLDivElement;
  let root: Root;
  let selected: Map<string, ForgeSelectionEntry>;
  let listed: InstalledPluginVm[] | null;
  let loadingFlags: boolean[];

  const render = async (props: Partial<React.ComponentProps<typeof PluginForgeAssets>> = {}) => {
    const onToggleItem = vi.fn((entry: ForgeSelectionEntry) => {
      selected = toggleForgeSelection(selected, entry)!;
    });
    await act(async () => root.render(
      <PluginForgeAssets
        canGenerate readOnly={false} onImported={() => {}}
        projectId={null}
        projectName={null}
        refreshToken={0}
        forgeSelection={selected}
        onToggleItem={onToggleItem}
        onItemsListed={(items) => { listed = items; }}
        onLoadingChange={(flag) => { loadingFlags.push(flag); }}
        {...props}
      />,
    ));
    return onToggleItem;
  };

  const openDetails = async (index = 0) => {
    const button = host.querySelectorAll<HTMLButtonElement>('[data-plugin-details]')[index];
    expect(button).toBeDefined();
    await act(async () => button.click());
    const sheets = document.querySelectorAll<HTMLElement>('[data-plugin-sheet]');
    expect(sheets).toHaveLength(1);
    return sheets[0];
  };

  it('renders only summary cards, with no feature rows or import actions until one drawer opens', async () => {
    const plugins = [0, 1, 3, 200].map(count => ({ ...deployTools, name: `tools-${count}`, pluginId: `install-${count}`,
      assets: Array.from({ length: count }, (_, i) => ({ ...deployTools.assets[i % 3], assetId: `${count}-${i}`, name: `hidden-${count}-${i}` })) }));
    listInstalledPluginsMock.mockResolvedValue(plugins);
    await render();
    const cards = host.querySelectorAll<HTMLElement>('[data-plugin-name]');
    expect(cards).toHaveLength(4);
    expect(host.querySelectorAll('li')).toHaveLength(0);
    expect(host.textContent).not.toContain('hidden-');
    expect(host.textContent).not.toContain(i18n.t('plugin.importSkill'));
    expect(checkboxes(host)).toHaveLength(3);
    expect(cards[1].querySelectorAll('[data-plugin-count]')).toHaveLength(1);
    expect(cards[2].querySelectorAll('[data-plugin-count]')).toHaveLength(3);
    expect(cards[3].querySelector('[data-plugin-count="agent"]')?.textContent).toContain('66');
    const sheet = await openDetails(3);
    expect(sheet.querySelectorAll('li[data-plugin-asset]')).toHaveLength(20);
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(1);
    await act(async () => sheet.querySelector<HTMLButtonElement>('[data-plugin-done]')!.click());
    expect(document.querySelector('[data-plugin-sheet]')).toBeNull();
    expect(host.querySelectorAll('li')).toHaveLength(0);
  });

  it('bounds mounted summary cards across pages without rescanning or losing selections', async () => {
    const plugins = Array.from({ length: 300 }, (_, i) => ({ ...deployTools, pluginId: `install-${i}`, name: `tools-${i}` }));
    const otherVersion = vi.fn(() => '1.2.0');
    Object.defineProperty(plugins[1], 'version', { get: otherVersion });
    listInstalledPluginsMock.mockResolvedValue(plugins);
    await render();
    const cards = () => Array.from(host.querySelectorAll<HTMLElement>('[data-plugin-name]'));
    expect(cards()).toHaveLength(12);
    expect(otherVersion).toHaveBeenCalled();
    otherVersion.mockClear();
    await act(async () => cards()[0].querySelector<HTMLButtonElement>('[role="checkbox"]')!.click());
    await render();
    expect(otherVersion).not.toHaveBeenCalled();
    const page = async (key: string) => act(async () => [...host.querySelectorAll('button')].find(b => b.textContent === i18n.t(key))!.click());
    await page('common.nextPage');
    expect(cards()).toHaveLength(12);
    expect(cards()[0].dataset.pluginName).toBe('tools-12');
    await page('common.previousPage');
    expect(cards()[0].querySelector('[role="checkbox"]')?.getAttribute('aria-checked')).toBe('true');
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(1);
  });

  it('searches descriptions, clears a no-match state and follows only the current installation', async () => {
    const newer = { ...deployTools, pluginId: 'other', assets: [deployTools.assets[2]] };
    listInstalledPluginsMock.mockResolvedValueOnce([deployTools, newer]).mockResolvedValue([newer]);
    await render();
    const sheet = await openDetails();
    const input = sheet.querySelector<HTMLInputElement>('[data-plugin-search]')!;
    const search = (value: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await search('  CUT A RELEASE  ');
    expect(sheet.querySelectorAll('li')).toHaveLength(1);
    expect(sheet.querySelector('li')?.textContent).toContain('release');
    await search('missing');
    expect(sheet.textContent).toContain(i18n.t('plugin.noMatches'));
    await search('');
    expect(sheet.querySelectorAll('li')).toHaveLength(3);
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(1);
    await render({ refreshToken: 1 });
    expect(document.querySelector('[data-plugin-sheet]')).toBeNull();
    expect((await openDetails()).querySelectorAll('li')).toHaveLength(1);
  });

  it('keeps user resize intent after narrowing, widening and reopening, and refreshes inside the sheet', async () => {
    const key = 'gold-band:sheet-size:context-management/plugin-details';
    const initial = window.innerWidth;
    const resize = (width: number) => act(async () => {
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: width });
      window.dispatchEvent(new Event('resize'));
      await new Promise(requestAnimationFrame);
    });
    try {
      localStorage.removeItem(key);
      await resize(1200);
      listInstalledPluginsMock.mockResolvedValue([deployTools]);
      await render();
      const sheet = await openDetails();
      const splitter = sheet.querySelector<HTMLElement>('[role="separator"]')!;
      await act(async () => splitter.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true })));
      expect.soft(sheet.style.width).toBe('604px');
      const preferred = localStorage.getItem(key);
      expect.soft(preferred).toBe('604');
      await resize(390);
      expect(sheet.style.width).toBe('374px');
      expect.soft(localStorage.getItem(key)).toBe(preferred);
      await resize(1200);
      expect(sheet.style.width).toBe(`${preferred}px`);
      const search = sheet.querySelector<HTMLInputElement>('[data-plugin-search]')!;
      await act(async () => sheet.querySelector<HTMLButtonElement>('[data-plugin-refresh]')!.click());
      expect(listInstalledPluginsMock).toHaveBeenCalledTimes(2);
      expect(sheet.querySelector('[data-plugin-search]')).toBe(search);
      await act(async () => sheet.querySelector<HTMLButtonElement>('[data-plugin-done]')!.click());
      await act(async () => root.render(null));
      await render();
      expect((await openDetails()).style.width).toBe('604px');
    } finally {
      await resize(initial);
      localStorage.removeItem(key);
    }
  });

  it('only observes viewport changes for a mounted drawer and coalesces a burst of resize events', async () => {
    const descriptor = Object.getOwnPropertyDescriptor(window, 'innerWidth')!;
    const measure = vi.fn(() => 1200);
    Object.defineProperty(window, 'innerWidth', { configurable: true, get: measure });
    const burst = async () => {
      measure.mockClear();
      await act(async () => {
        for (let i = 0; i < 100; i++) window.dispatchEvent(new Event('resize'));
        await new Promise(requestAnimationFrame);
      });
      return measure.mock.calls.length;
    };
    try {
      listInstalledPluginsMock.mockResolvedValue([deployTools]);
      await render();
      expect.soft(await burst()).toBe(0);
      const sheet = await openDetails();
      expect.soft(await burst()).toBe(1);
      const handle = sheet.querySelector<HTMLDivElement>('[role="separator"]')!;
      handle.setPointerCapture = vi.fn();
      handle.hasPointerCapture = () => false;
      const pointer = (name: string, clientX: number) => {
        const event = new MouseEvent(name, { bubbles: true, clientX });
        Object.defineProperty(event, 'pointerId', { value: 20 });
        handle.dispatchEvent(event);
      };
      await act(async () => pointer('pointerdown', 600));
      measure.mockClear();
      await act(async () => {
        for (let i = 1; i <= 100; i++) pointer('pointermove', 600 - i);
        await new Promise(requestAnimationFrame);
      });
      expect.soft(measure.mock.calls.length).toBeLessThanOrEqual(1);
      expect.soft(sheet.style.width).toBe('680px');
      await act(async () => pointer('pointercancel', 500));
      expect(sheet.style.width).toBe('580px');
      await act(async () => sheet.querySelector<HTMLButtonElement>('[data-plugin-done]')!.click());
      expect(await burst()).toBe(0);
    } finally {
      Object.defineProperty(window, 'innerWidth', descriptor);
    }
  });

  it('persists once per completed drag, not for constrained clicks, motion or cancellation', async () => {
    const key = 'gold-band:sheet-size:context-management/plugin-details';
    const width = window.innerWidth;
    localStorage.setItem(key, '604');
    const write = vi.spyOn(Storage.prototype, 'setItem');
    const writes = () => write.mock.calls.filter(([id]) => id === key);
    try {
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: 390 });
      listInstalledPluginsMock.mockResolvedValue([deployTools]);
      await render();
      const sheet = await openDetails();
      const handle = sheet.querySelector<HTMLDivElement>('[role="separator"]')!;
      handle.setPointerCapture = vi.fn();
      handle.hasPointerCapture = () => false;
      const pointer = (name: string, clientX: number) => act(async () => {
        const event = new MouseEvent(name, { bubbles: true, clientX });
        Object.defineProperty(event, 'pointerId', { value: 20 });
        handle.dispatchEvent(event);
      });
      await pointer('pointerdown', 20);
      await pointer('pointerup', 20);
      expect.soft(writes()).toHaveLength(0);
      expect.soft(localStorage.getItem(key)).toBe('604');
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1200 });
      await act(async () => {
        window.dispatchEvent(new Event('resize'));
        await new Promise(requestAnimationFrame);
      });
      await pointer('pointerdown', 596);
      await pointer('pointermove', 520);
      await pointer('pointercancel', 520);
      expect.soft(sheet.style.width).toBe('604px');
      await pointer('pointerdown', 596);
      await pointer('pointermove', 540);
      await pointer('pointermove', 490);
      expect.soft(writes()).toHaveLength(0);
      await pointer('pointerup', 490);
      expect(writes()).toEqual([[key, '710']]);
    } finally {
      write.mockRestore();
      localStorage.removeItem(key);
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: width });
    }
  });

  it.each(['failed refresh', 'auto-discovered again'])('closes immediately when forgetting succeeds despite %s', async scenario => {
    const manual = { ...deployTools, providerId: 'workbuddy', provenance: 'manual-directory' as const, canForget: true };
    const refresh = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockResolvedValueOnce([manual]).mockReturnValueOnce(refresh.promise);
    forgetWorkBuddySourceMock.mockReset().mockResolvedValue(true);
    await render();
    const sheet = await openDetails();
    await act(async () => [...sheet.querySelectorAll('button')].find(b => b.textContent === i18n.t('plugin.forget'))!.click());
    await act(async () => [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find(b => b.textContent === i18n.t('common.confirm'))!.click());
    expect.soft(document.querySelector('[data-plugin-sheet]')).toBeNull();
    await act(async () => {
      if (scenario === 'failed refresh') refresh.reject(new Error('offline'));
      else refresh.resolve([{ ...manual, provenance: 'desktop-bundled', canForget: false }]);
    });
    expect(document.querySelector('[data-plugin-sheet]')).toBeNull();
    if (scenario === 'failed refresh') expect(host.querySelector('[data-plugin-name]')).toBeNull();
    else expect(host.querySelector('[data-plugin-name]')?.textContent).toContain(i18n.t('plugin.desktopBundled'));
  });

  it('imports only after confirmation with the selected provider and install identity', async () => {
    listInstalledPluginsMock.mockResolvedValue([deployTools]);
    importPluginAssetMock.mockReset().mockResolvedValue(undefined);
    await render();
    await until(() => !!host.querySelector('[data-plugin-provider]'));
    const sheet = await openDetails();
    const importButton = [...sheet.querySelectorAll('button')].find(b => b.textContent === '导入 Skill')!;
    await act(async () => importButton.click());
    expect(importPluginAssetMock).not.toHaveBeenCalled();
    const confirm = [...document.querySelectorAll('[role="alertdialog"] button')].find(b => b.textContent === '确认') as HTMLButtonElement;
    await act(async () => confirm.click());
    expect(importPluginAssetMock).toHaveBeenCalledWith({ assetId: 'fixture-deploy', projectId: null });
    expect(sheet.textContent).toContain('已导入');
  });

  beforeEach(() => {
    vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
    invalidatePluginInventory(null);
    listInstalledPluginsMock.mockReset();
    selected = new Map();
    listed = null;
    loadingFlags = [];
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  });

  it('scans on mount, shows a loading state, then lists plugins and their forgeable assets', async () => {
    const scan = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockReturnValue(scan.promise);
    await render();
    // 扫描未返回前是加载态,不是“没有 plugin”。
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(1);
    expect(listInstalledPluginsMock).toHaveBeenCalledWith(null);
    expect(host.textContent).toContain('正在读取插件来源');
    expect(host.textContent).not.toContain('未发现已安装');
    expect(loadingFlags).toEqual([true]);

    await act(async () => scan.resolve([deployTools, solo]));
    expect(host.textContent).not.toContain('正在读取插件来源');
    // 摘要仅有整包入口。具体素材仅在选中插件的抽屉中挂载。
    expect(host.querySelector('[data-plugin-name="deploy-tools"]')?.textContent).toContain('Deploy Tools');
    expect(checkboxes(host)).toHaveLength(1);
    const sheet = await openDetails();
    expect(checkboxes(sheet).map((box) => box.getAttribute('aria-label'))).toEqual([
      i18n.t('plugin.selectPackage', { name: 'Deploy Tools' }), '选择 deploy', '选择 release', '选择 reviewer',
    ]);
    expect(host.textContent).not.toContain('ghost');
    expect(host.querySelector('[data-plugin-name="solo"]')?.textContent).toContain('没有可作为素材');
    expect(loadingFlags).toEqual([true, false]);
    expect([...host.querySelectorAll('button')].some(b => b.textContent === '从目录导入')).toBe(true);
    expect(selectWorkBuddySourceMock).not.toHaveBeenCalled();
    // 清单交给父级:父级据此维护勾选与“生成工作流”的素材列表(带核对用展示信息)。
    expect(listed).toEqual([deployTools, solo]);
  });

  it('leaves selection state with the parent and reports toggles', async () => {
    listInstalledPluginsMock.mockResolvedValue([deployTools]);
    const onToggleItem = await render();
    const sheet = await openDetails();

    expect(checkboxes(sheet)[1].getAttribute('aria-checked')).toBe('false');
    await act(async () => checkboxes(sheet)[1].click());
    expect(onToggleItem).toHaveBeenCalledTimes(1);
    expect(onToggleItem.mock.calls[0][0]).toMatchObject({ item: { assetId: 'fixture-deploy', catalog: 'plugin', source: 'global' } });
    // 组件不持有勾选:父级更新选择并重渲染后 checked 才变化。
    expect(checkboxes(sheet)[1].getAttribute('aria-checked')).toBe('false');
    await render();
    expect(checkboxes(sheet)[1].getAttribute('aria-checked')).toBe('true');
  });

  it('shows the empty state only after a successful scan found nothing', async () => {
    listInstalledPluginsMock.mockResolvedValue([]);
    await render();
    await until(() => host.textContent?.includes('此范围没有插件或手动来源。') ?? false);
    expect(checkboxes(host)).toHaveLength(0);
  });

  it('keeps the last good list when a refresh fails, and retries through the same scan', async () => {
    listInstalledPluginsMock.mockResolvedValueOnce([deployTools]).mockRejectedValueOnce({ code: 'app.unexpected', params: {} });
    await render();
    const sheet = await openDetails();

    // 父级刷新按钮触发重新扫描。
    await render({ refreshToken: 1 });
    await until(() => host.querySelector('[role="alert"]') !== null);
    // 局部失败不清空已展示的内容。
    expect(checkboxes(sheet).length).toBe(4);
    expect(loadingFlags).toEqual([true, false, true, false]);

    listInstalledPluginsMock.mockResolvedValue([deployTools, solo]);
    await act(async () => [...host.querySelectorAll('button')].find((button) => button.textContent?.includes('重试'))?.click());
    await until(() => host.querySelector('[role="alert"]') === null);
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(3);
    expect(host.querySelectorAll('[data-plugin-name]')).toHaveLength(2);
  });

  it('drops a late response from a superseded scan', async () => {
    const first = deferred<InstalledPluginVm[]>();
    const second = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    await render();
    // 切换了项目:新扫描取代旧扫描。
    await render({ projectId: 'project-fixture' });
    expect(listInstalledPluginsMock).toHaveBeenLastCalledWith('project-fixture');

    await act(async () => second.resolve([solo]));
    await act(async () => first.resolve([deployTools]));
    // 旧请求晚返回,不覆盖新项目的结果。
    expect(host.querySelectorAll('[data-plugin-name]')).toHaveLength(1);
    expect(host.querySelector('[data-plugin-name="solo"]')).not.toBeNull();
    expect(loadingFlags.at(-1)).toBe(false);
  });

  it('resets the loading flag when unmounted mid-scan', async () => {
    const scan = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockReturnValue(scan.promise);
    await render();
    expect(loadingFlags).toEqual([true]);
    await act(async () => root.render(null));
    // 切走页签后父级的刷新按钮不留转圈。
    expect(loadingFlags).toEqual([true, false]);
    await act(async () => scan.resolve([deployTools]));
    expect(listed).toBeNull();
  });

  it('withdraws the previous inventory and its confirmation before a new scope resolves or fails', async () => {
    const scan = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockResolvedValueOnce([deployTools]).mockReturnValueOnce(scan.promise);
    await render({ projectId: 'one' });
    const sheet = await openDetails();
    await act(async () => [...sheet.querySelectorAll('button')].find(b => b.textContent === '导入 Skill')!.click());
    expect(document.querySelector('[role="alertdialog"]')).not.toBeNull();
    await render({ projectId: 'two' });
    expect(host.querySelector('[data-plugin-name]')).toBeNull();
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    await act(async () => scan.reject(new Error('fixture')));
    expect(host.querySelector('[data-plugin-name]')).toBeNull();
  });

  it('shows different source identities for same-named CLI and manually selected definitions', async () => {
    listInstalledPluginsMock.mockResolvedValue([
      { ...deployTools, providerId: 'codebuddy-code', provenance: 'host-inventory' },
      { ...deployTools, pluginId: 'manual', providerId: 'workbuddy', provenance: 'manual-directory' },
    ]);
    await render();
    expect(host.querySelectorAll('[data-plugin-name][data-slot="card"]')).toHaveLength(2);
    expect(host.textContent).toContain('CodeBuddy Code（CLI）');
    expect(host.textContent).toContain('WorkBuddy · 手动来源');
  });

  it('keeps a newly opened plugin sheet when focus restoration for the previous sheet arrives late', async () => {
    listInstalledPluginsMock.mockResolvedValue([deployTools, { ...deployTools, pluginId: 'other', name: 'Second plugin' }]);
    await render();
    const first = await openDetails(0);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      await act(async () => first.querySelector<HTMLButtonElement>('[data-plugin-done]')!.click());
      await openDetails(1);
      await act(async () => { await vi.runOnlyPendingTimersAsync(); });
      expect(document.querySelector('[data-plugin-sheet]')).not.toBeNull();
    } finally { vi.useRealTimers(); }
  });

  it('labels bundled and registered desktop material without implying enablement; only a pinned source can be forgotten', async () => {
    listInstalledPluginsMock.mockResolvedValue([
      { ...deployTools, providerId: 'workbuddy', provenance: 'desktop-bundled' },
      { ...deployTools, pluginId: 'registered', providerId: 'workbuddy', provenance: 'desktop-registry', canForget: true },
    ]);
    await render();
    const [bundled, registered] = host.querySelectorAll('[data-plugin-name]');
    expect(bundled.textContent).toContain('WorkBuddy · 桌面版内置');
    expect(bundled.textContent).not.toContain('移除来源');
    expect(registered.textContent).toContain('已登记（不表示已启用）');
    const bundledSheet = await openDetails(0);
    expect(bundledSheet.textContent).not.toContain('移除来源');
    await act(async () => bundledSheet.querySelector<HTMLButtonElement>('[data-plugin-done]')!.click());
    expect((await openDetails(1)).textContent).toContain('移除来源');
  });

  it('still allows import without generation, but never offers writes in a read-only view', async () => {
    listInstalledPluginsMock.mockResolvedValue([deployTools]);
    await render({ canGenerate: false });
    expect(checkboxes(host)).toHaveLength(0);
    const sheet = await openDetails();
    expect(sheet.textContent).toContain('导入 Skill');
    expect(checkboxes(sheet)).toHaveLength(0);
    await render({ canGenerate: true, readOnly: true });
    expect(checkboxes(host)).toHaveLength(0);
    expect(document.querySelector('[data-plugin-sheet]')).toBeNull();
    const readOnly = await openDetails();
    expect(checkboxes(readOnly)).toHaveLength(0);
    expect(readOnly.textContent).not.toContain('导入 Skill');
  });

  it('shows the unsupported directory in the affected Skill row without disabling generation', async () => {
    const blocked = { ...deployTools.assets[0], importable: false, importBlocker: { code: 'unsupported-directory', path: 'examples' } };
    listInstalledPluginsMock.mockResolvedValue([{ ...deployTools, assets: [blocked, ...deployTools.assets.slice(1)] }]);
    const toggle = await render();
    const [row, command, agent] = (await openDetails()).querySelectorAll('li[data-plugin-asset]');
    expect(row.textContent).toContain('不支持的目录');
    expect(row.textContent).toContain('examples');
    expect(row.textContent).toContain('可用于生成');
    expect(row.textContent).not.toContain('导入 Skill');
    expect(command.textContent).not.toContain('examples');
    expect(agent.textContent).not.toContain('examples');
    await act(async () => checkboxes(row)[0].click());
    expect(toggle).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ item: { assetId: blocked.assetId, catalog: 'plugin', source: 'global' } }));
  });

  it.each([
    [{ code: 'unsupported-file' }, '不支持的文件类型'],
    [{ code: 'hidden-entry' }, '隐藏项'],
    [{ code: 'special-entry' }, '特殊文件系统条目'],
    [{ code: 'depth-limit', limit: 5 }, '超过 5 层'],
    [{ code: 'file-size-limit', limit: 1536 }, '超过 1.5 KiB'],
    [{ code: 'bundle-size-limit', limit: 3 * 1024 * 1024 }, '整个包超过 3 MiB'],
    [{ code: 'file-count-limit', limit: 17 }, '超过 17 个'],
    [{ code: 'file-count-limit' }, '文件数量超过上限'],
    [{ code: 'file-size-limit', limit: -1 }, '单个文件超过大小上限'],
    [{ code: 'inspection-incomplete' }, '未能完整检查包内容'],
    [{ code: 'unrecognized-code', path: 'not-for-display' }, '具体原因未知'],
    [undefined, '具体原因未知'],
  ] as const)('explains the reported import blocker without inventing missing details (%j)', async (importBlocker, expected) => {
    listInstalledPluginsMock.mockResolvedValue([{ ...deployTools, assets: [{ ...deployTools.assets[0], importable: false, importBlocker }] }]);
    await render();
    const row = (await openDetails()).querySelector('li[data-plugin-asset]')!;
    expect(row.textContent).toContain(expected);
    expect(row.textContent).not.toMatch(/undefined|null|\{\{|plugin\.importBlocker|not-for-display|unrecognized-code|fixture-deploy/);
  });

  it('wraps long bundle-relative paths, but does not expose absolute paths or parent traversal', async () => {
    const relative = `assets/${'a'.repeat(140)}.py`;
    const assets = [relative, 'C:\\private\\entry.py', '../private/entry.py'].map((path, index) => ({
      ...deployTools.assets[0], assetId: `blocked-${index}`, importable: false, importBlocker: { code: 'unsupported-file', path },
    }));
    listInstalledPluginsMock.mockResolvedValue([{ ...deployTools, assets }]);
    await render();
    const [safe, absolute, traversal] = (await openDetails()).querySelectorAll('li[data-plugin-asset]');
    expect(safe.querySelector('bdi.break-all')?.textContent).toBe(relative);
    for (const row of [absolute, traversal]) {
      expect(row.textContent).toContain('不支持的文件类型');
      expect(row.textContent).not.toContain('private');
    }
  });

  it('offers to forget an unavailable manual source, not its files or a same-named host source', async () => {
    const stale = { ...deployTools, pluginId: 'old', providerId: 'workbuddy', provenance: 'manual-directory', unavailable: true, assets: [] };
    listInstalledPluginsMock.mockResolvedValueOnce([deployTools, stale]).mockResolvedValue([deployTools]);
    await render();
    expect(host.textContent).toContain('来源已失效');
    forgetWorkBuddySourceMock.mockReset().mockResolvedValue(true);
    const staleSheet = await openDetails(1);
    const forget = [...staleSheet.querySelectorAll('button')].find(b => b.textContent === '移除来源')!;
    await act(async () => forget.click());
    const dialogButton = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find(b => b.textContent === label)!;
    await act(async () => dialogButton('取消').click());
    expect(forgetWorkBuddySourceMock).not.toHaveBeenCalled();
    await act(async () => forget.click());
    await act(async () => { const ok = dialogButton('确认'); ok.click(); ok.click(); });
    expect(forgetWorkBuddySourceMock).toHaveBeenCalledExactlyOnceWith(null, 'old');
    expect(host.querySelectorAll('[data-plugin-name]')).toHaveLength(1);
    expect(document.querySelector('[data-plugin-sheet]')).toBeNull();
    expect(host.querySelector('[data-plugin-provider="claude-acp"]')).not.toBeNull();
  });

  it('replaces only the chosen scope’s manual source; cancel/duplicate picker calls have no effect', async () => {
    const manual: InstalledPluginVm = { ...solo, providerId: 'workbuddy', provenance: 'manual-directory', pluginId: 'old' };
    const replacement = { ...manual, pluginId: 'new', name: 'replacement' };
    listInstalledPluginsMock.mockResolvedValueOnce([deployTools, manual]).mockResolvedValue([deployTools, replacement]);
    const wait = deferred<InstalledPluginVm | null>();
    selectWorkBuddySourceMock.mockReset().mockReturnValueOnce(wait.promise).mockResolvedValueOnce(replacement);
    await render({ projectId: 'one', projectName: 'Fixture' });
    const choose = [...host.querySelectorAll('button')].find(b => b.textContent === '更换目录');
    expect(choose).toBeDefined();
    expect(host.textContent).toContain('只加入素材列表，不安装插件');
    if (!choose) throw new Error('Missing change-directory button');
    await act(async () => { choose.click(); choose.click(); });
    expect(selectWorkBuddySourceMock).toHaveBeenCalledExactlyOnceWith('one');
    await act(async () => wait.resolve(null));
    expect(host.querySelector('[data-plugin-name="solo"]')).not.toBeNull();
    await act(async () => choose.click());
    expect(host.querySelector('[data-plugin-name="solo"]')).toBeNull();
    expect(host.querySelector('[data-plugin-name="replacement"]')).not.toBeNull();
    expect(host.querySelector('[data-plugin-name="deploy-tools"]')).not.toBeNull();
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(2);
  });

  it('does not replay a failed scan on re-entry and lets the new view load cleanly', async () => {
    const retry = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockRejectedValueOnce({ code: 'app.unexpected', params: {} }).mockReturnValueOnce(retry.promise);
    await render();
    expect(host.querySelector('[role="alert"]')).not.toBeNull();
    await act(async () => root.render(null));
    loadingFlags = [];
    await render();
    await act(async () => retry.resolve([]));
    expect(loadingFlags).toEqual([true, false]);
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(2);
    expect(host.querySelector('[role="alert"]')).toBeNull();
  });

  it('shares an in-flight scan across unmounts and treats only refresh token changes as requests', async () => {
    const first = deferred<InstalledPluginVm[]>();
    const next = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockReturnValueOnce(first.promise).mockReturnValue(next.promise);
    await render();
    await act(async () => root.render(null));
    await render();
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(1);
    await act(async () => first.resolve([deployTools]));
    const card = host.querySelector('[data-plugin-name]');
    expect(card).not.toBeNull();
    await render({ refreshToken: 1 });
    expect(host.querySelector('[data-plugin-name]')).toBe(card);
    await act(async () => root.render(null));
    await render({ refreshToken: 1 });
    await act(async () => next.resolve([]));
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(2);
    await act(async () => root.render(null));
    loadingFlags = [];
    listed = null;
    await render({ refreshToken: 1 });
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain('此范围没有插件或手动来源。');
    expect(loadingFlags).not.toContain(true);
    expect(listed).toEqual([]);
  });

  it('isolates successful results by project ID and evicts the least recently visited of eight scopes', async () => {
    listInstalledPluginsMock.mockImplementation(async (projectId: string) => [{ ...solo, name: projectId }]);
    for (let i = 0; i < 8; i++) await render({ projectId: `p${i}` });
    await render({ projectId: 'p0' });
    expect(host.querySelector('[data-plugin-name="p0"]')).not.toBeNull();
    await render({ projectId: 'p8' });
    await render({ projectId: 'p0' });
    await render({ projectId: 'p1' });
    expect(listInstalledPluginsMock.mock.calls.flat()).toEqual(['p0', 'p1', 'p2', 'p3', 'p4', 'p5', 'p6', 'p7', 'p8', 'p1']);
  });

  it('drops dependent global snapshots on manual project refresh but scans only the visible scope', async () => {
    listInstalledPluginsMock.mockResolvedValue([]);
    await render();
    await render({ projectId: 'one' });
    await render({ projectId: 'two' });
    await render({ projectId: 'two', refreshToken: 1 });
    expect(listInstalledPluginsMock.mock.calls.flat()).toEqual([null, 'one', 'two', 'two']);
    await render({ projectId: 'one', refreshToken: 1 });
    await render({ refreshToken: 1 });
    await render({ projectId: 'two', refreshToken: 1 });
    expect(listInstalledPluginsMock.mock.calls.flat()).toEqual([null, 'one', 'two', 'two', 'one', null]);
  });

  it('invalidates only the changed project even if its directory picker finishes on a different tab', async () => {
    const picked = deferred<InstalledPluginVm | null>();
    selectWorkBuddySourceMock.mockReset().mockReturnValueOnce(picked.promise);
    listInstalledPluginsMock.mockResolvedValue([]);
    await render();
    await render({ projectId: 'one' });
    await act(async () => [...host.querySelectorAll('button')].find(b => b.textContent === '从目录导入')!.click());
    await render({ projectId: 'two' });
    await act(async () => picked.resolve(solo));
    await render();
    await render({ projectId: 'one' });
    expect(listInstalledPluginsMock.mock.calls.flat()).toEqual([null, 'one', 'two', 'one']);
  });

  it('invalidates all scopes on global source changes and never publishes an older in-flight scan', async () => {
    const picked = deferred<InstalledPluginVm | null>();
    selectWorkBuddySourceMock.mockReset().mockReturnValueOnce(picked.promise);
    const stale = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockResolvedValueOnce([]).mockResolvedValueOnce([])
      .mockReturnValueOnce(stale.promise).mockResolvedValue([deployTools]);
    await render({ projectId: 'one' });
    await render();
    await act(async () => [...host.querySelectorAll('button')].find(b => b.textContent === '从目录导入')!.click());
    const onItemsListed = vi.fn();
    await render({ projectId: 'two', onItemsListed });
    await act(async () => picked.resolve(deployTools));
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(3);
    await act(async () => stale.resolve([solo]));
    expect(host.querySelector('[data-plugin-name="deploy-tools"]')).not.toBeNull();
    expect(onItemsListed).toHaveBeenCalledTimes(1);
    await render({ projectId: 'one' });
    await render();
    expect(listInstalledPluginsMock.mock.calls.flat()).toEqual(['one', null, 'two', 'two', 'one', null]);
  });

  it('coalesces same-scope refreshes to one trailing inventory read', async () => {
    const scan = deferred<InstalledPluginVm[]>();
    listInstalledPluginsMock.mockReturnValueOnce(scan.promise).mockResolvedValueOnce([deployTools]);
    await render(); await render({ refreshToken: 1 }); await render({ refreshToken: 2 });
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(1);
    await act(async () => scan.resolve([]));
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(2);
    expect(host.querySelector('[data-plugin-name="deploy-tools"]')).not.toBeNull();
  });

  it('reveals large packages in batches without resetting the visible rows or reading again', async () => {
    const assets = Array.from({ length: 200 }, (_, index) => ({ ...deployTools.assets[1], assetId: `command-${index}`, name: `Command ${index}` }));
    listInstalledPluginsMock.mockResolvedValue([{ ...deployTools, assets }]);
    await render();
    expect(host.querySelector('[data-plugin-asset]')).toBeNull();
    const sheet = await openDetails();
    const disclose = () => sheet.querySelector<HTMLButtonElement>('[data-plugin-more]')!;
    const rows = () => sheet.querySelectorAll('[data-plugin-asset]');
    expect(rows()).toHaveLength(20);
    const first = rows()[0];
    await act(async () => disclose().click());
    expect(rows()).toHaveLength(40);
    expect(rows()[0]).toBe(first);
    await act(async () => disclose().click());
    expect(rows()).toHaveLength(60);
    await act(async () => sheet.querySelector<HTMLButtonElement>('[data-plugin-done]')!.click());
    expect(document.querySelector('[data-plugin-asset]')).toBeNull();
    expect(listInstalledPluginsMock).toHaveBeenCalledTimes(1);
  });

  it('renders without checkboxes when forging is unavailable', async () => {
    listInstalledPluginsMock.mockResolvedValue([deployTools]);
    await render({ canGenerate: false });
    await until(() => host.querySelector('[data-plugin-name="deploy-tools"]') !== null);
    expect(checkboxes(host)).toHaveLength(0);
    expect((await openDetails()).textContent).toContain('deploy');
  });
});
