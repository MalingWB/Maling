// @vitest-environment jsdom
import { act, StrictMode, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { useAgentCommands, useCommandMenuProbe, useSkillCatalog } from '../src/hooks/useAgentCommands';
import { buildSlashCatalog, flattenSlashCatalog } from '../src/lib/slash-command';
import { useSlashCommandController } from '../src/hooks/useSlashCommandController';
import { SlashCommandMenu } from '../src/components/conversation/SlashCommandMenu';
import { getAgentCommandCatalog, probeAgent, cancelAgentProbe } from '../src/api';
import type { AcpCommandCatalogVm } from '../src/types';

const handlers = vi.hoisted(() => new Set<(event: { payload: unknown }) => void>());
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async (_name, handler) => {
  handlers.add(handler); return () => handlers.delete(handler);
}) }));
vi.mock('../src/api/shared', () => ({ isTauriRuntime: () => true }));
vi.mock('../src/api', () => ({ getAgentCommandCatalog: vi.fn(), probeAgent: vi.fn(), cancelAgentProbe: vi.fn(async () => {}) }));
vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
let dispose: (() => void) | undefined;
afterEach(() => { dispose?.(); handlers.clear(); vi.clearAllMocks(); });

function commandNames(result: ReturnType<typeof useAgentCommands>) {
  const groups = buildSlashCatalog('', [], result.commands, result.skills);
  return flattenSlashCatalog(groups).map(item => item.name).join(',');
}

const cold: AcpCommandCatalogVm = {
  agentType: 'codex-acp', projectId: 'p', acpCommands: null, updatedAt: null, skillCommands: [],
};

it('reports a failed catalog read without losing a prior observation', async () => {
  vi.mocked(getAgentCommandCatalog).mockResolvedValueOnce({
    agentType: 'codex-acp', projectId: 'p', acpCommands: [{ name: 'known', description: '' }],
    skillCommands: [], updatedAt: '2026-01-01T00:00:00Z',
  }).mockRejectedValueOnce({ code: 'agent.command-read-failed' });
  function Consumer() {
    const result = useAgentCommands('codex-acp', 'C:/repo');
    return <div>{result.status} {commandNames(result)}</div>;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  await act(async () => root.render(<Consumer />));
  await act(async () => {
    for (const handler of handlers) handler({ payload: { agentType: 'codex-acp', projectId: 'p' } });
  });
  expect(host.textContent).toBe('failed known');
});

it('drops stale skills on agent switch and settles an empty or failed lookup', async () => {
  const row = { name: 'review', description: 'Review' };
  vi.mocked(getAgentCommandCatalog).mockImplementation(async (agentType, _path, _project, includeSkills) => {
    if (agentType === 'three') throw new Error('offline');
    return { ...cold, agentType, acpCommands: [], skillCommands: agentType === 'one' && includeSkills ? [row] : [] };
  });
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  function Consumer({ agent }: { agent: string }) {
    const catalog = useAgentCommands(agent, 'C:/repo');
    useCommandMenuProbe(catalog, true);
    return <span>{catalog.status}:{catalog.skills.map(skill => skill.name).join()}</span>;
  }
  for (const [agent, state] of [['one','idle:review'],['two','idle:'],['three','failed:'],['','idle:']]) {
    await act(async () => root.render(<Consumer agent={agent} />));
    expect(host.textContent).toBe(state);
  }
});

it('resolves inline Skill sources for the current scope without an ACP probe', async () => {
  vi.mocked(getAgentCommandCatalog).mockImplementation(async (agentType, _path, projectId, includeSkills) => ({
    ...cold, agentType, projectId: projectId!,
    skillCommands: includeSkills ? [{ name: 'review', description: '', skillSource: projectId }] : [],
  }));
  function SkillConsumer({ scope, active }: { scope: string | null; active: boolean }) {
    useSkillCatalog(scope, active);
    return null;
  }
  function Composer({ project, active }: { project: string; active: boolean }) {
    const catalog = useAgentCommands('codex-acp', 'C:/repo', null, project);
    return <><SkillConsumer scope={catalog.catalogKey} active={active} />{catalog.skills[0]?.skillSource}</>;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  await act(async () => root.render(<Composer project="one" active={false} />));
  expect(getAgentCommandCatalog).toHaveBeenCalledExactlyOnceWith('codex-acp', 'C:/repo', 'one', false);
  await act(async () => root.render(<Composer project="one" active />));
  expect(host.textContent).toBe('one');
  await act(async () => root.render(<Composer project="two" active />));
  expect(host.textContent).toBe('two');
  expect(probeAgent).not.toHaveBeenCalled();
});

it('shares requests and ignores diagnostics for another agent or workspace', async () => {
  vi.mocked(getAgentCommandCatalog).mockResolvedValue(cold);
  function Consumer() { useAgentCommands('codex-acp', 'C:/repo'); return null; }
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  await act(async () => root.render(<><Consumer /><Consumer /></>));
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(1);
  vi.mocked(getAgentCommandCatalog).mockClear();
  await act(async () => {
    for (const handler of handlers) handler({ payload: { agentType: 'claude-acp', workspacePath: 'C:/repo' } });
    for (const handler of handlers) handler({ payload: { agentType: 'codex-acp', workspacePath: 'C:/other' } });
  });
  expect(getAgentCommandCatalog).not.toHaveBeenCalled();
  await act(async () => {
    for (const handler of handlers) handler({ payload: { agentType: 'codex-acp', workspacePath: 'C:/repo' } });
  });
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(1);
});

it('filters production project events and coalesces an in-flight burst into one trailing read', async () => {
  const catalog = { ...cold, projectId: 'project-1', acpCommands: [], updatedAt: '2026-01-01' };
  let finish!: (catalog: AcpCommandCatalogVm) => void;
  vi.mocked(getAgentCommandCatalog).mockResolvedValueOnce(catalog)
    .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockResolvedValue(catalog);
  function Consumer() { useAgentCommands('codex-acp', 'C:/repo'); return null; }
  const root = createRoot(document.createElement('div'));
  dispose = () => act(() => root.unmount());
  await act(async () => root.render(<><Consumer /><Consumer /></>));
  const emit = (projectId: string) => {
    for (const handler of handlers) handler({ payload: { agentType: 'codex-acp', projectId } });
  };
  await act(async () => emit('project-2'));
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(1);
  await act(async () => emit('project-1'));
  await act(async () => { for (let i = 0; i < 20; i++) emit('project-1'); });
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(2);
  await act(async () => finish(catalog));
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(3);
});

it('does not publish a late catalog after changing workspace', async () => {
  let finish!: (catalog: AcpCommandCatalogVm) => void;
  vi.mocked(getAgentCommandCatalog).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockResolvedValue({ ...cold, acpCommands: [{ name: 'new-command', description: 'new' }], updatedAt: '2026-01-01' });
  function Consumer({ path }: { path: string }) {
    const { commands } = useAgentCommands('codex-acp', path);
    return <div>{commands.map(command => command.name).join(',')}</div>;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  await act(async () => root.render(<Consumer path="C:/old" />));
  await act(async () => root.render(<Consumer path="C:/new" />));
  expect(host.textContent).toContain('new-command');
  await act(async () => finish({ ...cold, acpCommands: [{ name: 'old-command', description: 'old' }], updatedAt: '2026-01-01' }));
  expect(host.textContent).toContain('new-command');
  expect(host.textContent).not.toContain('old-command');
});

it('probes once per menu intent, retains Skills and releases only the last consumer', async () => {
  const catalog: AcpCommandCatalogVm = {
    projectId: 'p', agentType: 'codex-acp', acpCommands: null, updatedAt: null,
    skillCommands: [{ name: 'local', description: '' }],
  };
  vi.mocked(getAgentCommandCatalog).mockResolvedValue(catalog);
  let finish!: (value: {status: 'unchanged'}) => void;
  vi.mocked(probeAgent).mockImplementation(() => new Promise(resolve => { finish = resolve; }));
  function Consumer({ open }: {open: boolean}) {
    const result = useAgentCommands('codex-acp', 'C:/repo', null, 'p');
    useCommandMenuProbe(result, open);
    return <div>{result.status} {commandNames(result)}</div>;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  const render = (first: boolean, second: boolean) => act(async () => {
    root.render(<><Consumer open={first} /><Consumer open={second} /></>);
  });
  await render(false, false);
  expect(probeAgent).not.toHaveBeenCalled();
  await render(true, true);
  expect(probeAgent).toHaveBeenCalledTimes(1);
  expect(host.textContent).toContain('checking local');
  await render(false, true);
  expect(cancelAgentProbe).not.toHaveBeenCalled();
  await act(async () => finish({status:'unchanged'}));
  expect(host.textContent).toContain('idle local');
  await render(false, false);
  await render(true, false);
  await render(false, false);
  expect(cancelAgentProbe).toHaveBeenCalledTimes(1);
});

it('an explicit empty session overrides the project commands without probing', async () => {
  vi.mocked(getAgentCommandCatalog).mockResolvedValue({
    projectId: 'p', agentType: 'codex-acp', updatedAt: '10Z',
    acpCommands: [{name:'old',description:''}], skillCommands: [{name:'visible',description:''}],
  });
  function Consumer() {
    const result = useAgentCommands('codex-acp', 'C:/repo', [], 'p');
    useCommandMenuProbe(result, true);
    return <div>{commandNames(result)}</div>;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  await act(async () => root.render(<Consumer />));
  expect(host.textContent).toBe('visible');
  expect(probeAgent).not.toHaveBeenCalled();
});

function renderProbe(strict = false) {
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  function Consumer({ path, open }: { path: string; open: boolean }) {
    const result = useAgentCommands('codex-acp', path, null, 'p');
    useCommandMenuProbe(result, open);
    return <button onClick={result.retry}>
      {result.status} {result.missing ? 'missing' : ''} {commandNames(result)}
    </button>;
  }
  const render = (path = 'C:/repo', open = true) => act(async () => {
    const menu = <Consumer path={path} open={open} />;
    root.render(strict ? <StrictMode>{menu}</StrictMode> : menu);
  });
  return { host, render };
}

it('keeps the open menu subscribed across equivalent Windows path spellings', async () => {
  vi.mocked(getAgentCommandCatalog).mockResolvedValue(cold);
  vi.mocked(probeAgent).mockImplementation(() => new Promise(() => {}));
  const { host, render } = renderProbe(true);
  await render();
  expect(host.textContent).toContain('checking');
  const request = vi.mocked(probeAgent).mock.calls[0][1];
  const reads = vi.mocked(getAgentCommandCatalog).mock.calls.length;
  await render('c:/REPO/');
  expect(cancelAgentProbe).not.toHaveBeenCalled();
  expect(probeAgent).toHaveBeenCalledTimes(1);
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(reads);
  expect(host.textContent).toContain('checking');
  await render('C:/different');
  expect(cancelAgentProbe).toHaveBeenCalledWith(request);
  expect(probeAgent).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain('checking');
});

it.each(['updated', 'unchanged', 'missing', 'skipped', 'cancelled', 'superseded', 'failed'] as const)(
  'ends %s without waiting for a catalog event', async status => {
    vi.mocked(getAgentCommandCatalog).mockResolvedValue(cold);
    vi.mocked(probeAgent).mockResolvedValue({ status, error: status === 'failed' ? { code: 'acp.timeout', params: {} } : null });
    const { host, render } = renderProbe();
    await render();
    expect(host.textContent).toContain(status === 'failed' ? 'failed' : 'idle');
    expect(probeAgent).toHaveBeenCalledTimes(1);
    if (status === 'missing' || status === 'failed') {
      await act(async () => host.querySelector('button')?.click());
      expect(probeAgent).toHaveBeenLastCalledWith('codex-acp', expect.any(String), 'retry', 'p', 'C:/repo');
      expect(probeAgent).toHaveBeenCalledTimes(2);
    }
  },
);

it('reads the now-validated launch catalog once after unchanged without an event or a Skills rescan', async () => {
  let finish!: () => void;
  vi.mocked(probeAgent).mockImplementationOnce(() => new Promise(resolve => {
    finish = () => resolve({ status: 'unchanged' });
  }));
  vi.mocked(getAgentCommandCatalog).mockResolvedValueOnce(cold)
    .mockResolvedValueOnce({ ...cold, skillCommands: [{ name: 'local', description: '' }] })
    .mockResolvedValue({ ...cold, acpCommands: [{ name: 'restored', description: '' }], updatedAt: '100Z' });
  const { host, render } = renderProbe();
  await render();
  expect(host.textContent).toContain('checking');
  expect(host.textContent).toContain('local');
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(2);
  await act(async () => finish());
  expect(host.textContent).toContain('restored');
  expect(host.textContent).toContain('local');
  expect(host.textContent).toContain('idle');
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(3);
  expect(getAgentCommandCatalog).toHaveBeenLastCalledWith('codex-acp', 'C:/repo', 'p', false);
  expect(probeAgent).toHaveBeenCalledTimes(1);
});

it('does not let a late outcome clear the next worktree request', async () => {
  vi.mocked(getAgentCommandCatalog).mockResolvedValue(cold);
  let late!: () => void;
  let fail!: () => void;
  vi.mocked(probeAgent)
    .mockImplementationOnce(() => new Promise(resolve => { late = () => resolve({ status: 'updated' }); }))
    .mockImplementationOnce(() => new Promise((_resolve, reject) => { fail = () => reject(new Error('channel closed')); }));
  const { host, render } = renderProbe();
  await render();
  await render('C:/next');
  expect(cancelAgentProbe).toHaveBeenCalledWith(vi.mocked(probeAgent).mock.calls[0][1]);
  const reads = vi.mocked(getAgentCommandCatalog).mock.calls.length;
  await act(async () => late());
  expect(host.textContent).toContain('checking');
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(reads);
  await act(async () => fail());
  expect(host.textContent).toContain('failed');
});

it('does not read a published catalog twice when the probe also returns updated', async () => {
  vi.mocked(getAgentCommandCatalog).mockResolvedValue(cold);
  let finish!: () => void;
  vi.mocked(probeAgent).mockImplementation(() => new Promise(resolve => {
    finish = () => resolve({ status: 'updated' });
  }));
  const { host, render } = renderProbe();
  await render();
  const reads = vi.mocked(getAgentCommandCatalog).mock.calls.length;
  vi.mocked(getAgentCommandCatalog).mockResolvedValue({
    ...cold, acpCommands: [{ name: 'published', description: '' }], updatedAt: '10Z',
  });
  await act(async () => {
    for (const handler of handlers) handler({ payload: { agentType: 'codex-acp', projectId: 'p', workspacePath: 'C:/repo' } });
  });
  await act(async () => finish());
  expect(host.textContent).toContain('published');
  expect(host.textContent).toContain('idle');
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(reads + 1);
});

it('keeps an observed session independent of a peer waiting for the project catalog', async () => {
  vi.mocked(getAgentCommandCatalog).mockResolvedValue(cold);
  vi.mocked(probeAgent).mockImplementation(() => new Promise(() => {}));
  function Consumer({ observed }: { observed: boolean }) {
    const result = useAgentCommands('codex-acp', 'C:/repo', observed ? [] : null, 'p');
    useCommandMenuProbe(result, true);
    return <span>{result.status}</span>;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  await act(async () => root.render(<><Consumer observed={false} /><Consumer observed /></>));
  expect(probeAgent).toHaveBeenCalledTimes(1);
  expect(host.lastElementChild?.textContent).toBe('idle');
  expect(host.firstElementChild?.textContent).toBe('checking');
});

it('scans Skills only once when two closed consumers reopen after spaced invalidations', async () => {
  let version = 0;
  vi.mocked(getAgentCommandCatalog).mockImplementation(async (_agent, _cwd, _project, includeSkills) => ({
    ...cold, updatedAt: '10Z',
    acpCommands: [{ name: `acp-${version}`, description: '' }],
    skillCommands: includeSkills ? [{ name: `skill-${version}`, description: '' }] : [],
  }));
  const scans = () => vi.mocked(getAgentCommandCatalog).mock.calls.filter(call => call[3]).length;
  function Consumer({ open }: { open: boolean }) {
    const result = useAgentCommands('codex-acp', 'C:/repo', null, 'p');
    useCommandMenuProbe(result, open);
    return <div>{commandNames(result)}</div>;
  }
  const host = document.createElement('div');
  const root = createRoot(host);
  dispose = () => act(() => root.unmount());
  const render = (open: boolean) => act(async () => root.render(<><Consumer open={open} /><Consumer open={open} /></>));
  await render(true);
  expect(scans()).toBe(1);
  expect(host.textContent).toContain('skill-0');
  await render(false);
  vi.mocked(getAgentCommandCatalog).mockClear();
  for (const event of [{ skillsOnly: true }, { skillsOnly: true }, { invalidated: true }]) {
    version++;
    await act(async () => {
      for (const handler of handlers) handler({ payload: { agentType: 'codex-acp', projectId: 'p', ...event } });
    });
  }
  expect(scans()).toBe(0);
  expect(host.textContent).toContain('acp-3');
  expect(host.textContent).not.toContain('skill-0');
  await render(true);
  expect(scans()).toBe(1);
  expect([...host.children].map(child => child.textContent)).toEqual(['acp-3,skill-3', 'acp-3,skill-3']);
  expect(probeAgent).not.toHaveBeenCalled();
});

it('drops a queued Skills scan when the last menu closes before the initial catalog read settles', async () => {
  let finish!: (catalog: AcpCommandCatalogVm) => void;
  vi.mocked(getAgentCommandCatalog).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockResolvedValue({ ...cold, acpCommands: [], skillCommands: [{ name: 'fresh', description: '' }] });
  const { host, render } = renderProbe();
  await render();
  await render('C:/repo', false);
  await act(async () => finish({ ...cold, acpCommands: [] }));
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(1);
  expect(probeAgent).not.toHaveBeenCalled();
  await render();
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain('fresh');
});

it('keeps a coalesced ACP read when the last menu closes during a Skills scan', async () => {
  let finish!: (catalog: AcpCommandCatalogVm) => void;
  const published = { ...cold, acpCommands: [{ name: 'published', description: '' }], updatedAt: '11Z' };
  vi.mocked(getAgentCommandCatalog).mockResolvedValueOnce({ ...cold, acpCommands: [], updatedAt: '10Z' })
    .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockResolvedValue(published);
  const { host, render } = renderProbe();
  await render();
  await act(async () => {
    for (const notify of handlers) {
      notify({ payload: { agentType: 'codex-acp', projectId: 'p', skillsOnly: true } });
      notify({ payload: { agentType: 'codex-acp', projectId: 'p' } });
    }
  });
  await render('C:/repo', false);
  await act(async () => finish({ ...cold, acpCommands: [], updatedAt: '10Z' }));
  expect(vi.mocked(getAgentCommandCatalog).mock.calls.map(args => args[3])).toEqual([false, true, false]);
  expect(host.textContent).toContain('published');
  expect(probeAgent).not.toHaveBeenCalled();
});

it('invalidates in-flight reads and probes without treating a Skills notification as intent', async () => {
  let finish!: (catalog: AcpCommandCatalogVm) => void;
  vi.mocked(getAgentCommandCatalog).mockResolvedValueOnce(cold)
    .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockResolvedValue({ ...cold, skillCommands: [{ name: 'new-skill', description: '' }] });
  vi.mocked(probeAgent).mockImplementation(() => new Promise(() => {}));
  const { host, render } = renderProbe();
  await render();
  const emit = (payload: object) => {
    for (const handler of handlers) handler({ payload: { agentType: 'codex-acp', ...payload } });
  };
  await act(async () => {
    emit({ invalidated: true });
    for (let i = 0; i < 20; i++) emit({ projectId: 'p', workspacePath: 'c:/REPO/', skillsOnly: true });
  });
  expect(cancelAgentProbe).toHaveBeenCalledTimes(1);
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(2);
  await act(async () => finish({ ...cold, acpCommands: [{ name: 'stale', description: '' }] }));
  expect(host.textContent).toContain('new-skill');
  expect(host.textContent).not.toContain('stale');
  expect(getAgentCommandCatalog).toHaveBeenCalledTimes(3);
  expect(probeAgent).toHaveBeenCalledTimes(1);
});

it('an explicit empty catalog never triggers Doctor and projects Skills when they arrive', async () => {
  const empty = { ...cold, acpCommands: [], updatedAt: '2026-01-01' };
  vi.mocked(getAgentCommandCatalog).mockResolvedValueOnce(empty)
    .mockResolvedValue({ ...empty, skillCommands: [{ name: 'skill', description: '' }] });
  const { host, render } = renderProbe();
  await render();
  await render('C:/repo', false);
  await render();
  expect(host.textContent).toContain('skill');
  expect(probeAgent).not.toHaveBeenCalled();
});

it('opens a cold slash menu only on user input, shows failure, and can retry with local Skills', async () => {
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.mocked(getAgentCommandCatalog).mockResolvedValueOnce(cold).mockResolvedValue({
    ...cold, skillCommands: [{ name: 'local', description: '' }],
  });
  let fail!: () => void;
  vi.mocked(probeAgent).mockImplementationOnce(() => new Promise(resolve => {
    fail = () => resolve({ status: 'failed', error: { code: 'acp.timeout', params: {} } });
  })).mockResolvedValueOnce({ status: 'unchanged' });
  function Composer() {
    const [input, setInput] = useState('/');
    const textareaRef = useRef<HTMLTextAreaElement>(null);
    const agent = useAgentCommands('codex-acp', 'C:/repo', null, 'p');
    const menu = useSlashCommandController({
      input, textareaRef, onInputChange: setInput, agentCommands: agent,
      contextKey: agent.catalogKey, groups: buildSlashCatalog('', [], agent.commands, agent.skills),
    });
    return <SlashCommandMenu variant="inline" open={menu.isOpen} groups={menu.filteredGroups}
      activeIndex={menu.activeIndex} onActiveIndexChange={menu.setActiveIndex}
      onDismiss={menu.dismiss} onSelect={menu.selectByIndex}>
      <textarea value={input} ref={textareaRef} onChange={event => menu.onUserInput(event.target.value)} />
    </SlashCommandMenu>;
  }
  const host = document.createElement('div');
  document.body.appendChild(host);
  const root = createRoot(host);
  dispose = () => { act(() => root.unmount()); host.remove(); };
  await act(async () => root.render(<Composer />));
  const textarea = host.querySelector('textarea')!;
  const enter = (value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, value);
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await enter('@');
  expect(probeAgent).not.toHaveBeenCalled();
  await enter('/');
  expect(host.querySelector('[data-slash-group-status="loading"]')).toBeTruthy();
  expect(host.textContent).toContain('/local');
  await act(async () => fail());
  const retry = host.querySelector<HTMLButtonElement>('[data-slash-group-status="error"] button');
  expect(retry).toBeTruthy();
  await act(async () => retry!.click());
  expect(probeAgent).toHaveBeenLastCalledWith('codex-acp', expect.any(String), 'retry', 'p', 'C:/repo');
  expect(host.querySelector('[data-slash-group-status]')).toBeFalsy();
  expect(host.textContent).toContain('/local');
});
