// @vitest-environment jsdom
import { act, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, onTestFinished, vi } from 'vitest';
import { AgentManagementPage } from '../src/pages/AgentManagementPage';
import { mockAgentRegistry } from '../src/mockData';
import { cancelAgentProbe, createAgent, deleteAgent, doctorAgent, getAgentBindingUsage, probeAgent, updateAgent } from '../src/api';
import { applyAgentDiagnosticUpdate, applyAgentModelConfigUpdate } from '../src/lib/agent-diagnostic-update';
import i18n from '../src/i18n';
import type { AgentRegistryVm } from '../src/types';

vi.mock('../src/api', async (importOriginal) => ({
  ...await importOriginal<typeof import('../src/api')>(),
  doctorAgent: vi.fn(),
  createAgent: vi.fn(),
  updateAgent: vi.fn(),
  deleteAgent: vi.fn(),
  getAgentBindingUsage: vi.fn(),
  probeAgent: vi.fn(),
  cancelAgentProbe: vi.fn(async () => {}),
}));
vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
let cleanup: (() => void) | undefined;
afterEach(() => {
  cleanup?.();
  vi.mocked(doctorAgent).mockReset();
  vi.clearAllMocks();
});

function snapshot(revision: number) {
  const source = structuredClone(mockAgentRegistry);
  return {
    ...source, observationRevision: revision,
    agents: source.agents.slice(0, 2).map(agent => ({
      ...agent, launchGeneration: 1, observationRevision: revision, diagnostic: null,
    })),
  };
}

async function management(initial: AgentRegistryVm) {
  let registry!: AgentRegistryVm;
  let publish!: React.Dispatch<React.SetStateAction<AgentRegistryVm | null>>;
  function Harness() {
    const [vm, setVm] = useState<AgentRegistryVm | null>(initial);
    registry = vm!;
    publish = setVm;
    return <AgentManagementPage vm={vm} loading={false} onRefresh={vi.fn()} onRegistryChange={setVm} />;
  }
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  cleanup = () => { act(() => root.unmount()); container.remove(); };
  await act(async () => root.render(<Harness />));
  const click = (key: string) => act(async () => {
    const button = [...document.querySelectorAll('button')].find(item => item.textContent === i18n.t(key))!;
    expect(button.disabled).toBe(false);
    button.click();
  });
  return { click, read: () => registry, publish };
}

it.each(['edit', 'delete'])('preserves a concurrent diagnostic and model event during %s of another Agent', async operation => {
  const initial = snapshot(1);
  const [target, other] = initial.agents;
  const { click, read, publish } = await management(initial);
  const response = snapshot(2);
  let finish!: () => void;
  const pending = new Promise<AgentRegistryVm>(resolve => { finish = () => resolve(response); });
  if (operation === 'edit') {
    response.agents[0].displayName = 'Renamed Agent';
    vi.mocked(updateAgent).mockReturnValueOnce(pending);
    await click('agentManagement.edit');
    const field = [...document.querySelectorAll('label')].find(label =>
      label.textContent?.startsWith(i18n.t('agentManagement.displayName')))!.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, 'Renamed Agent');
      field.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('common.save');
    expect(updateAgent).toHaveBeenCalledWith(target.agentType, expect.objectContaining({ displayName: 'Renamed Agent' }));
  } else {
    response.agents.shift();
    response.catalog.find(entry => entry.agentType === target.agentType)!.configured = false;
    vi.mocked(deleteAgent).mockReturnValueOnce(pending);
    vi.mocked(getAgentBindingUsage).mockResolvedValueOnce({
      workflowTemplateCount: 0, taskCount: 0, scheduledTaskCount: 0, unknownTaskCount: 0, unknownScheduledTaskCount: 0,
    });
    await click('agentManagement.delete');
    await click('agentManagement.deleteAction');
    expect(deleteAgent).toHaveBeenCalledWith(target.agentType);
  }
  const observed = { ...other, observationRevision: 3, diagnostic: { status: 'healthy', available: true, checkedAt: '100Z' } };
  const model = { ...observed, observationRevision: 4, modelBoundCatalogs: { fresh: [] } };
  const renamed = { ...response.agents[0], observationRevision: 5, diagnostic: observed.diagnostic };
  await act(async () => {
    publish(current => applyAgentDiagnosticUpdate(current, observed, 'registry'));
    publish(current => applyAgentModelConfigUpdate(current, { agent: model, modelId: 'fresh' }));
    if (operation === 'edit') publish(current => applyAgentDiagnosticUpdate(current, renamed, 'registry'));
  });
  const prior = read().agents.find(agent => agent.agentType === other.agentType)!;
  expect(prior).toMatchObject({ diagnostic: observed.diagnostic, modelBoundCatalogs: model.modelBoundCatalogs });
  await act(async () => finish());
  expect(read().agents.find(agent => agent.agentType === other.agentType)).toBe(prior);
  const changed = () => read().agents.find(agent => agent.agentType === target.agentType);
  if (operation === 'edit') {
    expect(changed()?.displayName).toBe('Renamed Agent');
    expect(changed()?.diagnostic).toEqual(observed.diagnostic);
    await act(async () => publish(current => applyAgentDiagnosticUpdate(current, target, 'registry')));
    expect(changed()?.displayName).toBe('Renamed Agent');
    expect(changed()?.diagnostic).toEqual(observed.diagnostic);
  } else {
    expect(changed()).toBeUndefined();
    expect(read().catalog.find(entry => entry.agentType === target.agentType)?.configured).toBe(false);
    await act(async () => publish(current => applyAgentDiagnosticUpdate(current, target, 'registry')));
    expect(changed()).toBeUndefined();
  }
});

it.each([true, false])('keeps the first automatic check when a new Agent event arrives before its save response (%s)', async early => {
  if (!HTMLElement.prototype.scrollIntoView) {
    HTMLElement.prototype.scrollIntoView = vi.fn();
    onTestFinished(() => { Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView'); });
  }
  const initial = snapshot(1);
  const target = initial.agents.shift()!;
  const entry = initial.catalog.find(row => row.agentType === target.agentType)!;
  entry.configured = false;
  const { click, read, publish } = await management(initial);
  const response = snapshot(2);
  response.agents[0].launchGeneration = 3;
  const observed = { ...response.agents[0], observationRevision: 3, diagnostic: { status: 'healthy', available: true, checkedAt: '99Z' } };
  let finish!: () => void;
  vi.mocked(createAgent).mockReturnValueOnce(new Promise(resolve => { finish = () => resolve(response); }));
  await click('agentManagement.addAgent');
  const option = [...document.querySelectorAll<HTMLElement>('[cmdk-item]')].find(item => item.textContent === entry.label);
  expect(option?.getAttribute('aria-disabled')).not.toBe('true');
  act(() => option!.click());
  await click('common.save');
  expect(createAgent).toHaveBeenCalledWith(target.agentType, expect.anything());
  const emit = () => act(async () => publish(current => applyAgentDiagnosticUpdate(current, observed, 'registry')));
  if (early) await emit();
  await act(async () => finish());
  if (!early) await emit();
  await act(async () => publish(current => applyAgentDiagnosticUpdate(current, target, 'registry')));
  expect(read().agents.filter(agent => agent.agentType === target.agentType)).toEqual([observed]);
  expect(read().catalog.find(row => row.agentType === target.agentType)?.configured).toBe(true);
});

it('shows cache repair after a failed manual check and removes it on recovery', async () => {
  const initial = structuredClone(mockAgentRegistry);
  initial.agents = [{ ...initial.agents[0], command: 'npx', cacheRepairAvailable: false, diagnostic: null }];
  const failed = structuredClone(initial);
  failed.observationRevision = failed.agents[0].observationRevision = 2;
  failed.agents[0].cacheRepairAvailable = true;
  failed.agents[0].diagnostic = {
    status: 'unhealthy', available: false, checkedAt: '101Z',
    error: { code: 'acp.adapter-exited', params: { reason: 'npm error code ENOENT' } },
  };
  const healthy = structuredClone(initial);
  healthy.observationRevision = healthy.agents[0].observationRevision = 3;
  healthy.agents[0].diagnostic = { status: 'healthy', available: true, checkedAt: '102Z' };
  vi.mocked(doctorAgent).mockResolvedValueOnce(failed).mockResolvedValueOnce(healthy);
  function Harness() {
    const [vm, setVm] = useState<AgentRegistryVm | null>(initial);
    return <AgentManagementPage vm={vm} loading={false} onRefresh={vi.fn()} onRegistryChange={setVm} />;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  cleanup = () => act(() => root.unmount());
  await act(async () => root.render(<Harness />));
  const button = (name: string) => [...host.querySelectorAll('button')].find(item => item.textContent === name);
  const check = () => act(async () => button(i18n.t('agentManagement.diagnose'))!.click());
  const repair = () => button(i18n.t('agentManagement.cacheRepair.action'));
  expect(repair()).toBeUndefined();
  await check();
  expect(repair()?.disabled).toBe(false);
  await check();
  expect(repair()).toBeUndefined();
  expect(doctorAgent).toHaveBeenCalledTimes(2);
});

it('applies out-of-order manual completions only to their requested Agent', async () => {
  const initial = structuredClone(mockAgentRegistry);
  initial.agents = [initial.agents[0], { ...initial.agents[0], agentType: 'other-agent' }];
  for (const agent of initial.agents) agent.diagnostic = undefined;
  const finish: (() => void)[] = [];
  vi.mocked(doctorAgent).mockImplementation(agentType => new Promise(resolve => {
    const result = structuredClone(initial);
    const index = result.agents.findIndex(agent => agent.agentType === agentType);
    result.observationRevision = result.agents[index].observationRevision = 2 + index;
    result.agents[index].diagnostic = { status: 'healthy', available: true, checkedAt: '10Z' };
    finish[index] = () => resolve(result);
  }));
  function Harness() {
    const [vm, setVm] = useState<AgentRegistryVm | null>(initial);
    return <>
      <output>{vm?.agents.filter(agent => agent.diagnostic?.available).length}</output>
      <AgentManagementPage vm={vm} loading={false} onRefresh={vi.fn()} onRegistryChange={setVm} />
    </>;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  cleanup = () => act(() => root.unmount());
  await act(async () => root.render(<Harness />));
  const buttons = [...host.querySelectorAll('button')].filter(button => button.textContent === i18n.t('agentManagement.diagnose'));
  await act(async () => { buttons[0].click(); buttons[1].click(); });
  await act(async () => finish[1]());
  expect(host.querySelector('output')?.textContent).toBe('1');
  await act(async () => finish[0]());
  expect(host.querySelector('output')?.textContent).toBe('2');
});

it('checks a management intent once after the registry arrives and releases only pending requests', async () => {
  const vm = structuredClone(mockAgentRegistry);
  vm.agents = vm.agents.slice(0, 1);
  const host = document.createElement('div');
  const root = createRoot(host);
  cleanup = () => act(() => root.unmount());
  let finish!: () => void;
  vi.mocked(probeAgent).mockImplementation(() => new Promise(resolve => {
    finish = () => resolve({ status: 'unchanged' });
  }));
  const render = (registry: AgentRegistryVm | null, managementIntent?: number) =>
    act(async () => root.render(<AgentManagementPage vm={registry} loading={!registry}
      managementIntent={managementIntent} onRefresh={vi.fn()} onRegistryChange={vi.fn()} />));
  await render(vm);
  await render(null, 1);
  expect(probeAgent).not.toHaveBeenCalled();
  await render(vm, 1);
  await render(structuredClone(vm), 1);
  expect(probeAgent).toHaveBeenCalledTimes(1);
  expect(probeAgent).toHaveBeenCalledWith(vm.agents[0].agentType, expect.any(String), 'management');
  expect(host.querySelector('[aria-busy="true"]')).toBeTruthy();
  await act(async () => finish());
  expect(host.querySelector('[aria-busy="true"]')).toBeFalsy();
  await render(vm, 2);
  expect(cancelAgentProbe).not.toHaveBeenCalled();
  await render(vm);
  expect(cancelAgentProbe).toHaveBeenCalledTimes(1);
  expect(cancelAgentProbe).toHaveBeenCalledWith(vi.mocked(probeAgent).mock.calls[1][1]);
});

it('a completed diagnostic clears its spinner and permits retry while another Agent has no result', async () => {
  const initial = structuredClone(mockAgentRegistry);
  initial.agents = [initial.agents[0], { ...initial.agents[0], agentType: 'codebuddy-code', displayName: 'CodeBuddy' }];
  for (const agent of initial.agents) agent.diagnostic = undefined;
  let finish!: (result: AgentRegistryVm) => void;
  vi.mocked(doctorAgent).mockReturnValue(new Promise((resolve) => { finish = resolve; }));
  function Harness() {
    const [vm, setVm] = useState<AgentRegistryVm | null>(initial);
    return <AgentManagementPage vm={vm} loading={false} onRefresh={() => {}} onRegistryChange={setVm} />;
  }
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  cleanup = () => { act(() => root.unmount()); container.remove(); };
  await act(async () => root.render(<Harness />));
  const buttons = [...container.querySelectorAll('button')].filter((button) => button.textContent === i18n.t('agentManagement.diagnose'));
  await act(async () => buttons[1].click());
  expect(buttons[1].getAttribute('aria-busy')).toBe('true');
  expect(buttons[1].disabled).toBe(true);
  expect(buttons[0].disabled).toBe(false);
  await act(async () => buttons[1].click());
  expect(doctorAgent).toHaveBeenCalledTimes(1);

  const completed = structuredClone(initial);
  completed.observationRevision = completed.agents[1].observationRevision = 2;
  completed.agents[1].diagnostic = {
    status: 'unhealthy',
    available: false,
    checkedAt: new Date().toISOString(),
    error: {
      code: 'acp.adapter-exited',
      params: {
        method: 'initialize',
        exitCode: 1,
        reason: 'npm error code ENOENT\nnpm error path C:\\Users\\Administrator\\AppData\\Local\\npm-cache\\_npx\\dead\\package.json',
      },
    },
  };
  await act(async () => finish(completed));
  expect(buttons[1].getAttribute('aria-busy')).toBe('false');
  expect(buttons[1].disabled).toBe(false);
  expect(buttons[1].textContent).toBe(i18n.t('agentManagement.diagnose'));
  const localized = i18n.t('errors.acp.adapter-exited-with-code', { method: 'initialize', exitCode: 1 });
  expect(container.textContent).toContain(i18n.t('agentManagement.diagnosticFailed', { reason: 'npm error code ENOENT' }));
  expect(container.textContent).not.toContain(localized);
  expect(container.textContent).toContain('ENOENT');
  expect(container.textContent).not.toContain('package.json');
  expect(container.textContent).not.toContain('ACP adapter transport interrupted');
  expect(buttons[0].disabled).toBe(false);
});
