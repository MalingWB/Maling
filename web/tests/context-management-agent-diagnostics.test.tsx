/** @vitest-environment jsdom */
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { doctorAgent } from '@/api';
import { TooltipProvider } from '@/components/ui/tooltip';
import i18n, { displayAppError } from '@/i18n';
import { mockAgentRegistry } from '@/mockData';
import { ContextManagementPage } from '@/pages/ContextManagementPage';
import type { AgentRegistryVm } from '@/types';

vi.mock('@/api', () => ({
  doctorAgent: vi.fn(),
  listMcpServers: async () => [{ id: 'test', transport: 'http', name: 'Test', managed: false, enabled: true }],
  subscribeRuntimeAssetInstalled: async () => () => {},
  subscribeRuntimeAssetUninstalled: async () => () => {},
}));
vi.mock('@/components/prompt-kit/markdown', () => ({ Markdown: () => null }));

let root: Root;
let host: HTMLDivElement;
let initial: AgentRegistryVm;
let update: (registry: AgentRegistryVm) => void;
const buttons = () => Array.from(host.querySelectorAll<HTMLButtonElement>('[data-testid="mcp-agent-overflow"] button'));
const click = (index: number) => act(async () => buttons()[index].click());
const result = (index: number) => {
  const next = structuredClone(initial);
  next.observationRevision = next.agents[index].observationRevision = 2 + index;
  next.agents[index].mcpHttpSupported = true;
  next.agents[index].diagnostic = { status: 'healthy', available: true, checkedAt: '10Z' };
  return next;
};
function Harness() {
  const [registry, setRegistry] = useState<AgentRegistryVm | null>(initial);
  update = setRegistry;
  return <TooltipProvider>
    <output>{registry?.agents.filter(item => item.diagnostic?.available).length}</output>
    <ContextManagementPage initialTab="mcp" agentRegistry={registry} onAgentRegistryChange={setRegistry} />
  </TooltipProvider>;
}
beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.spyOn(Element.prototype, 'clientWidth', 'get').mockReturnValue(300);
  initial = structuredClone(mockAgentRegistry);
  initial.agents = initial.agents.slice(0, 2).map(a => ({ ...a, diagnostic: null, mcpHttpSupported: null }));
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  await act(async () => root.render(<Harness />));
  expect(buttons().map(button => button.disabled)).toEqual([false, false]);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.mocked(doctorAgent).mockReset();
});

it('keeps other Agents updated by registry events while the MCP diagnostic is running', async () => {
  let finish!: () => void;
  vi.mocked(doctorAgent).mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(result(0)); }));
  await click(0);
  expect(buttons()[0].getAttribute('aria-busy')).toBe('true');
  await act(async () => update(result(1)));
  await act(async () => finish());
  expect(host.querySelector('output')?.textContent).toBe('2');
});

it('reports an IPC failure, clears the busy state and allows retry', async () => {
  const error = { code: 'agent.probe-failed', params: {} };
  const message = displayAppError(i18n.t, error);
  vi.mocked(doctorAgent).mockRejectedValueOnce(error).mockResolvedValueOnce(result(0));
  await click(0);
  expect(buttons()[0].disabled).toBe(false);
  expect(host.textContent).toContain(message);
  await click(0);
  expect(host.textContent).not.toContain(message);
  expect(host.querySelector('output')?.textContent).toBe('1');
});

it('tracks each requested Agent independently, including reversed response order', async () => {
  const finish: Array<() => void> = [];
  vi.mocked(doctorAgent).mockImplementation(id => new Promise(resolve => {
    const index = initial.agents.findIndex(agent => agent.agentType === id);
    finish[index] = () => resolve(result(index));
  }));
  await click(0);
  await click(0);
  await click(1);
  expect(doctorAgent).toHaveBeenCalledTimes(2);
  await act(async () => finish[1]());
  expect(buttons().map(button => button.getAttribute('aria-busy'))).toEqual(['true', 'false']);
  await act(async () => finish[0]());
  expect(host.querySelector('output')?.textContent).toBe('2');
});
