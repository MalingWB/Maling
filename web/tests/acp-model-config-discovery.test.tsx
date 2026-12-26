/** @vitest-environment jsdom */
import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { AcpModelThoughtSelects } from '@/components/acp/AcpModelThoughtSelects';
import { TooltipProvider } from '@/components/ui/tooltip';
import type { AcpSelectConfigOptionVm, ManagedAgentVm } from '@/types';
import i18n from '@/i18n';
import { createAcpSessionConfigViewModel } from '@/lib/acp-session-config';
import groupedModels from '../../tests/fixtures/acp-grouped-models.json';

const fetchConfig = vi.hoisted(() => vi.fn());
vi.mock('@/api', () => ({ fetchAgentModelConfig: fetchConfig }));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement;
let root: Root;
const onModel = vi.fn();
const onOption = vi.fn();
const THOUGHT: AcpSelectConfigOptionVm = {
  id: 'reasoning_effort', category: 'thought_level', name: 'Reasoning', currentValue: 'high',
  options: [{ value: 'high', name: 'High' }],
} as AcpSelectConfigOptionVm;
beforeEach(async () => {
  await i18n.changeLanguage('zh-CN');
  fetchConfig.mockReset(); onModel.mockReset(); onOption.mockReset();
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); });
async function render(modelId: string, catalogs: Record<string, AcpSelectConfigOptionVm[]> = {}) {
  await act(async () => root.render(<TooltipProvider><AcpModelThoughtSelects
    agentType="cursor" models={[{ id: 'a', name: 'A' }, { id: 'b', name: 'B' }]}
    modelValue={modelId} configOptions={[]} modelBoundCatalogs={catalogs}
    onModelChange={onModel} onConfigOptionChange={onOption}
  /></TooltipProvider>));
}
async function toggleMenu() {
  const trigger = host.querySelector<HTMLButtonElement>('button[data-slot="dropdown-menu-trigger"]')!;
  await act(async () => {
    const event = new MouseEvent('pointerdown', { bubbles: true, button: 0 });
    Object.defineProperties(event, { pointerId: { value: 1 }, pointerType: { value: 'mouse' } });
    trigger.dispatchEvent(event);
  });
}
const menu = () => document.querySelector('[data-slot="dropdown-menu-content"]');
const discoveryItem = () => document.querySelector<HTMLElement>('[data-acp-model-config-discovery]');

it.each(['single', 'composite'])('selects the second provider’s same-name model in the %s menu', async (layout) => {
  const config = createAcpSessionConfigViewModel({ configOptions: [groupedModels] });
  await act(async () => root.render(<TooltipProvider><AcpModelThoughtSelects
    models={config.availableModels} modelValue={groupedModels.currentValue} onModelChange={onModel}
    thoughtLevel={layout === 'composite' ? THOUGHT : null}
  /></TooltipProvider>));
  expect(host.querySelector('button')).not.toBeNull();
  await toggleMenu();
  if (layout === 'composite') {
    const modelSection = menu()!.querySelector<HTMLElement>('[data-slot="dropdown-menu-sub-trigger"]')!;
    await act(async () => modelSection.click());
  }
  const groupLabels = [...document.querySelectorAll('[data-slot="dropdown-menu-label"]')].map(label => label.textContent);
  expect(groupLabels).toEqual(['Official', 'Company proxy']);
  const options = [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"]')]
    .filter(item => item.textContent?.includes('Shared'));
  expect(options.map(item => item.getAttribute('aria-label'))).toEqual(['Official / Shared', 'Company proxy / Shared']);
  await act(async () => options[1].click());
  expect(onModel).toHaveBeenCalledWith('["proxy","shared"]');
});

it.each(['single', 'composite'])('switches between the provider default and identically named providers in the %s menu', async (layout) => {
  const selector = {
    ...groupedModels,
    options: groupedModels.options.map(group => ({
      ...group,
      name: 'Company',
      options: group.options.map(({ value, name }) => ({ value, name })),
    })),
  };
  const config = createAcpSessionConfigViewModel({ configOptions: [selector] });
  const defaultLabel = i18n.t('conversation.home.providerDefaultModel');
  function Picker() {
    const [value, setValue] = React.useState<string | null>(null);
    return <AcpModelThoughtSelects
      models={config.availableModels} modelValue={value} unspecifiedModelLabel={defaultLabel}
      onModelChange={next => { onModel(next); setValue(next); }}
      thoughtLevel={layout === 'composite' ? THOUGHT : null}
    />;
  }
  await act(async () => root.render(<TooltipProvider><Picker /></TooltipProvider>));
  const triggerValue = () => host.querySelector('[data-acp-config-value]')?.textContent;
  const modelSection = () => menu()!.querySelector<HTMLElement>('[data-slot="dropdown-menu-sub-trigger"]')!;
  expect(triggerValue()).toBe(defaultLabel);
  await toggleMenu();
  if (layout === 'composite') {
    expect(modelSection().textContent).toContain(defaultLabel);
    await act(async () => modelSection().click());
  }
  const defaultItem = () => [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"]')]
    .find(item => item.textContent === defaultLabel)!;
  expect(defaultItem().getAttribute('aria-checked')).toBe('true');
  const groupLabels = [...document.querySelectorAll('[data-slot="dropdown-menu-label"]')].map(label => label.textContent);
  expect(groupLabels).toEqual(['Company (official)', 'Company (proxy)']);
  const options = [...document.querySelectorAll<HTMLElement>('[role="menuitemradio"]')]
    .filter(item => item.textContent?.includes('Shared'));
  expect(options.map(item => item.getAttribute('aria-label')))
    .toEqual(['Company (official) / Shared', 'Company (proxy) / Shared']);
  await act(async () => options[1].click());
  expect(onModel).toHaveBeenCalledWith('["proxy","shared"]');
  expect(triggerValue()).toBe('Company (proxy) / Shared');
  if (layout === 'single') await toggleMenu();
  else expect(modelSection().textContent).toContain('Company (proxy) / Shared');
  await act(async () => defaultItem().click());
  expect(onModel).toHaveBeenLastCalledWith(null);
  expect(triggerValue()).toBe(defaultLabel);
});

it('lives in the dropdown instead of the toolbar and only fetches on selection', async () => {
  await render('a');
  expect(host.textContent).not.toContain('获取模型配置');
  expect(discoveryItem()).toBeNull();
  await toggleMenu();
  expect(discoveryItem()?.textContent).toBe('获取模型配置');
  expect(menu()?.textContent).toContain('尚未获取此模型的配置');
  expect(fetchConfig).not.toHaveBeenCalled();
  // Pinned to the bottom of the scrolling menu so long model lists never hide it.
  const footer = document.querySelector('[data-acp-model-config-discovery-footer]')!;
  expect(menu()?.lastElementChild).toBe(footer);
  expect(footer.classList).toContain('sticky');
  expect(footer.classList).toContain('-bottom-1');
  expect(footer.classList).toContain('bg-popover');
});

it('shows loading immediately, keeps the menu open, and reveals fetched sections in place', async () => {
  let resolve!: (agent: ManagedAgentVm) => void;
  fetchConfig.mockReturnValue(new Promise<ManagedAgentVm>((done) => { resolve = done; }));
  await render('a');
  await toggleMenu();
  await act(async () => discoveryItem()!.click());
  expect(fetchConfig).toHaveBeenCalledWith('cursor', 'a');
  expect(menu()).not.toBeNull();
  expect(discoveryItem()?.textContent).toBe('正在获取…');
  expect(discoveryItem()?.hasAttribute('data-disabled')).toBe(true);
  await act(async () => discoveryItem()!.click());
  expect(fetchConfig).toHaveBeenCalledTimes(1);
  // Success: the agent registry update delivers the observed catalog; single menu becomes composite.
  await act(async () => { resolve({} as ManagedAgentVm); });
  await render('a', { a: [THOUGHT] });
  expect(menu()).not.toBeNull();
  expect(document.querySelector('[data-acp-composite-section="thought_level"]')).not.toBeNull();
  expect(discoveryItem()).toBeNull();
  expect(onModel).not.toHaveBeenCalled(); expect(onOption).not.toHaveBeenCalled();
});

it('keeps failures retryable across menu reopen and ignores late results for another model', async () => {
  fetchConfig.mockRejectedValueOnce({ code: 'acp.model-config-unavailable', params: {} });
  await render('a');
  await toggleMenu();
  await act(async () => discoveryItem()!.click());
  await vi.waitFor(() => expect(discoveryItem()?.textContent).toBe('重试'));
  expect(menu()?.textContent).toContain('可以继续使用当前设置');
  await toggleMenu();
  expect(menu()).toBeNull();
  await toggleMenu();
  expect(discoveryItem()?.textContent).toBe('重试');

  let resolve!: (agent: ManagedAgentVm) => void;
  fetchConfig.mockReturnValueOnce(new Promise<ManagedAgentVm>((done) => { resolve = done; }));
  await act(async () => discoveryItem()!.click());
  await render('b');
  expect(discoveryItem()?.textContent).toBe('获取模型配置');
  await act(async () => { resolve({} as ManagedAgentVm); });
  expect(discoveryItem()?.textContent).toBe('获取模型配置');
  expect(onModel).not.toHaveBeenCalled(); expect(onOption).not.toHaveBeenCalled();
});

it('keeps discovery available for the same model when a previous launch finishes late', async () => {
  const renderLaunch = (launchGeneration: number) => act(async () => root.render(
    <TooltipProvider><AcpModelThoughtSelects
      agentType="cursor" launchGeneration={launchGeneration} models={[{ id: 'a', name: 'A' }]}
      modelValue="a" modelConfigObserved={false} onModelChange={onModel}
    /></TooltipProvider>,
  ));
  let finish!: (agent: ManagedAgentVm) => void;
  fetchConfig.mockReturnValueOnce(new Promise<ManagedAgentVm>(resolve => { finish = resolve; }));
  await renderLaunch(3);
  await toggleMenu();
  await act(async () => discoveryItem()!.click());
  expect(discoveryItem()?.hasAttribute('data-disabled')).toBe(true);
  await renderLaunch(4);
  await act(async () => finish({ agentType: 'cursor', launchGeneration: 3, modelBoundCatalogs: { a: [] } } as unknown as ManagedAgentVm));
  expect(discoveryItem()?.textContent).toBe('获取模型配置');
  fetchConfig.mockReturnValueOnce(new Promise(() => {}));
  await act(async () => discoveryItem()!.click());
  expect(fetchConfig).toHaveBeenCalledTimes(2);
  expect(fetchConfig).toHaveBeenLastCalledWith('cursor', 'a', 4);
});

it('follows the caller-supplied observation for session composite sections', async () => {
  const renderSession = (modelConfigObserved: boolean) => act(async () => root.render(<TooltipProvider><AcpModelThoughtSelects
    agentType="cursor" models={[{ id: 'a', name: 'A' }, { id: 'b', name: 'B' }]}
    modelValue="b" compositeSections={[]} modelConfigObserved={modelConfigObserved}
    onModelChange={onModel} onConfigOptionChange={onOption}
  /></TooltipProvider>));
  await renderSession(false);
  await toggleMenu();
  expect(discoveryItem()?.textContent).toBe('获取模型配置');
  fetchConfig.mockResolvedValue({} as ManagedAgentVm);
  await act(async () => discoveryItem()!.click());
  expect(fetchConfig).toHaveBeenCalledWith('cursor', 'b');
  await renderSession(true);
  expect(menu()).not.toBeNull();
  expect(discoveryItem()).toBeNull();
});

it('treats an observed empty model catalog as fetched', async () => {
  await render('a', { a: [] });
  await toggleMenu();
  expect(menu()).not.toBeNull();
  expect(discoveryItem()).toBeNull();
  expect(fetchConfig).not.toHaveBeenCalled();
});
