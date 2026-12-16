/** @vitest-environment jsdom */
import { act, StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { AppProviders } from '@/components/AppProviders';
import i18n from '@/i18n';
import { AGENT_MODEL_CONFIG_UPDATED_EVENT } from '@/lib/agent-diagnostic-update';
import type { AgentRegistryVm } from '@/types';

vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));

let previous: string;
let host: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  previous = location.href;
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  history.replaceState(null, '', previous);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

async function openApp(path: string) {
  history.replaceState(null, '', path);
  await act(async () => root.render(<StrictMode><AppProviders><App /></AppProviders></StrictMode>));
}

it('publishes ordered, immutable preview registry and model observations', async () => {
  const initial = await browserApi.getAgentRegistry();
  const agent = initial.agents[0];
  const model = agent.supportedModels![0].id;
  const before = structuredClone(initial);
  const observed = await browserApi.fetchAgentModelConfig(agent.agentType, model);
  const later = await browserApi.doctorAgent(agent.agentType);
  expect(initial).toEqual(before);
  expect(observed.observationRevision).toBeGreaterThan(initial.observationRevision!);
  expect(later.observationRevision).toBeGreaterThan(observed.observationRevision!);
  expect(later.agents.every(row => row.observationRevision === later.observationRevision)).toBe(true);
  expect(later.agents[0].modelBoundCatalogs?.[model]).toEqual(observed.modelBoundCatalogs?.[model]);
});

function button(key: string) {
  const found = Array.from(host.querySelectorAll('button')).find(element => element.textContent === i18n.t(key));
  expect(found).toBeDefined();
  return found!;
}

async function setupRegistry(needsWorkspace = false) {
  const bootstrap = await browserApi.getAppBootstrap();
  const source = await browserApi.getAgentRegistry();
  const agent = { ...source.agents[0], displayName: 'Synthetic global Agent', diagnostic: null, launchGeneration: 1 };
  const registry = { ...source, agents: [agent] };
  const read = vi.spyOn(browserApi, 'getAgentRegistry').mockResolvedValue(registry);
  vi.spyOn(browserApi, 'getAppBootstrap').mockResolvedValue({ ...bootstrap, needsWorkspace });
  return { bootstrap, agent, registry, read };
}

it.each([false, true])('keeps the global Agent registry when opening chat after workbench workspace selection (%s)', async select => {
  const { agent, read, bootstrap } = await setupRegistry(true);
  const choose = vi.spyOn(browserApi, 'chooseWorkspace').mockResolvedValue({ ...bootstrap, needsWorkspace: false, repoRoot: 'C:/isolated/workspace' });
  await openApp('/tasks');
  const pick = button('common.selectWorkspace');
  expect(read).toHaveBeenCalledTimes(1);
  if (select) {
    await act(async () => pick.click());
    expect(choose).toHaveBeenCalledTimes(1);
  }
  await act(async () => {
    history.pushState(null, '', '/chat/agents');
    window.dispatchEvent(new PopStateEvent('popstate'));
  });
  expect(host.textContent).toContain(agent.displayName);
  expect(read).toHaveBeenCalledTimes(1);
});

it('refreshes the global registry once on demand in the workbench', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  const { registry, agent, read } = await setupRegistry();
  await openApp('/agents');
  const initial = read.mock.calls.length;
  await act(async () => vi.advanceTimersByTimeAsync(30_000));
  expect({ initial, idle: read.mock.calls.length - initial }).toEqual({ initial: 1, idle: 0 });
  read.mockResolvedValue({ ...registry, agents: [{ ...agent, displayName: 'Manually refreshed Agent' }] });
  await act(async () => button('common.refresh').click());
  expect(read).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain('Manually refreshed Agent');
});

it('allows manual recovery after a failed workbench registry load', async () => {
  const { read, agent } = await setupRegistry();
  read.mockRejectedValueOnce(new Error('synthetic unavailable'));
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  await openApp('/agents');
  expect(warn).toHaveBeenCalledWith('Failed to load the Agent registry');
  expect(host.textContent).not.toContain(agent.displayName);
  await act(async () => button('common.refresh').click());
  expect(read).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain(agent.displayName);
});

it.each(['/agents', '/chat/agents'])('keeps a newer diagnostic when an old manual refresh completes on %s', async path => {
  const { agent, registry, read } = await setupRegistry();
  await openApp(path);
  let finish!: (result: AgentRegistryVm) => void;
  read.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  await act(async () => button('common.refresh').click());
  expect(read).toHaveBeenCalledTimes(2);
  expect(button('common.refresh').disabled).toBe(true);
  const healthy = i18n.t('agentManagement.status.healthy');
  expect(host.textContent).not.toContain(healthy);
  const next = {
    ...agent,
    observationRevision: agent.observationRevision! + 1,
    launchGeneration: 2,
    diagnostic: { status: 'healthy', available: true, checkedAt: '2026-12-01T00:00:00Z' },
    modelBoundCatalogs: { synthetic: [] },
  };
  await act(async () => {
    window.dispatchEvent(new CustomEvent(AGENT_MODEL_CONFIG_UPDATED_EVENT, {
      detail: { agent: next, modelId: 'synthetic' },
    }));
  });
  expect(host.textContent).toContain(healthy);
  await act(async () => finish(registry));
  expect(button('common.refresh').disabled).toBe(false);
  expect(host.textContent).toContain(healthy);
  expect(read).toHaveBeenCalledTimes(2);
});
