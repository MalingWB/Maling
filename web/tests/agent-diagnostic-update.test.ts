import { expect, it } from 'vitest';
import { applyAgentDiagnosticUpdate, applyAgentModelConfigUpdate, applyAgentRegistryChange } from '../src/lib/agent-diagnostic-update';
import { mockAgentRegistry } from '../src/mockData';
import { parseTimestamp } from '../src/lib/datetime';

it('does not turn an unobserved local placeholder or an invalid revision into a desktop observation', () => {
  const registry = structuredClone(mockAgentRegistry);
  const source = registry.agents[0];
  for (const observationRevision of [undefined, 0, -1, 1.5, Number.POSITIVE_INFINITY]) {
    const agent = { ...source, observationRevision, modelBoundCatalogs: { unknown: [] } };
    expect(applyAgentDiagnosticUpdate(registry, agent, 'registry')).toBe(registry);
    expect(applyAgentModelConfigUpdate(registry, { agent, modelId: 'unknown' })).toBe(registry);
    expect(applyAgentRegistryChange(registry, { ...registry, observationRevision }, source.agentType)).toBe(registry);
  }
});

it('orders observations from the same launch by committed snapshot even when the clock moves backwards', () => {
  const registry = structuredClone(mockAgentRegistry);
  const old = {
    ...registry.agents[0], launchGeneration: 7, observationRevision: 2,
    diagnostic: { status: 'healthy', available: true, checkedAt: '2026-12-01T12:00:00Z' },
  };
  registry.agents[0] = old;
  const actual = {
    ...old, observationRevision: 3,
    diagnostic: { status: 'unhealthy', available: false, checkedAt: '2026-12-01T11:59:00Z' },
  };
  const updated = applyAgentDiagnosticUpdate(registry, actual)!;
  expect(updated.agents[0].diagnostic).toEqual(actual.diagnostic);
  expect(applyAgentDiagnosticUpdate(updated, old)).toBe(updated);
  const lateModel = { ...old, modelBoundCatalogs: { outdated: [] } };
  expect(applyAgentModelConfigUpdate(updated, { agent: lateModel, modelId: 'outdated' })).toBe(updated);
  const staleLaunch = { ...old, launchGeneration: 6, observationRevision: 4 };
  expect(applyAgentDiagnosticUpdate(updated, staleLaunch)).toBe(updated);
});

it('preserves a newer model observation when an older doctor completion has the identical timestamp', () => {
  const registry = structuredClone(mockAgentRegistry);
  const agent = { ...registry.agents[0], launchGeneration: 1, observationRevision: 4 };
  registry.agents[0] = agent;
  const observed = { ...agent, modelBoundCatalogs: { live: [] }, observationRevision: 6 };
  const updated = applyAgentModelConfigUpdate(registry, { agent: observed, modelId: 'live' })!;
  const late = { ...agent, observationRevision: 5 };
  expect(applyAgentDiagnosticUpdate(updated, late)).toBe(updated);
  expect(updated.agents[0].modelBoundCatalogs).toEqual({ live: [] });
});

it('accepts a committed launch change before Save returns but rejects an unrelated same-generation launch', () => {
  const registry = structuredClone(mockAgentRegistry);
  const previous = { ...registry.agents[0], launchGeneration: 7, observationRevision: 2 };
  registry.agents[0] = previous;
  const next = { ...previous, args: ['--new'], launchGeneration: 8, observationRevision: 3 };
  const updated = applyAgentDiagnosticUpdate(registry, next, 'registry')!;
  expect(updated.agents[0]).toBe(next);
  expect(applyAgentDiagnosticUpdate(updated, { ...next, observationRevision: 4, args: ['--wrong'] }, 'registry')).toBe(updated);
  expect(applyAgentDiagnosticUpdate(updated, previous)).toBe(updated);
});

it('keeps a recreated Agent across a late delete and rejects events predating a confirmed removal', () => {
  const initial = { ...structuredClone(mockAgentRegistry), observationRevision: 1 };
  const old = { ...initial.agents[0], launchGeneration: 1, observationRevision: 1 };
  initial.agents[0] = old;
  const id = old.agentType;
  const deletion = { ...structuredClone(initial), observationRevision: 3 };
  deletion.agents.shift();
  deletion.catalog.find(entry => entry.agentType === id)!.configured = false;
  const newer = { ...old, displayName: 'Recreated', launchGeneration: 3, observationRevision: 5 };
  const removed = applyAgentRegistryChange(initial, deletion, id);
  expect(applyAgentDiagnosticUpdate(removed, { ...old, observationRevision: 2 }, 'registry')).toBe(removed);
  expect(applyAgentRegistryChange(removed, initial, id)).toBe(removed);
  for (const merged of [
    applyAgentRegistryChange(applyAgentDiagnosticUpdate(initial, newer, 'registry'), deletion, id),
    applyAgentDiagnosticUpdate(removed, newer, 'registry'),
  ]) {
    if (!merged) throw new Error('Expected a registry for the recreated Agent');
    expect(merged.agents.filter(row => row.agentType === id)).toEqual([newer]);
    expect(merged.catalog.find(row => row.agentType === id)?.configured).toBe(true);
    expect(applyAgentDiagnosticUpdate(merged, old, 'registry')).toBe(merged);
  }
});

it('applies saved preferences without discarding a newer targeted model response', () => {
  const initial = structuredClone(mockAgentRegistry);
  const saved = structuredClone(initial);
  saved.observationRevision = 2;
  for (const row of saved.agents) row.observationRevision = 2;
  const target = saved.agents[0];
  target.displayName = 'New name';
  target.primaryAgentDir = '.renamed';
  const model = { ...target, observationRevision: 3, modelBoundCatalogs: { newest: [] } };
  const latest = applyAgentModelConfigUpdate(initial, { agent: model, modelId: 'newest' });
  const final = applyAgentRegistryChange(latest, saved, target.agentType, initial.agents[0]);
  expect(final?.agents[0]).toMatchObject({
    displayName: 'New name', primaryAgentDir: '.renamed', observationRevision: 3,
    modelBoundCatalogs: { newest: [] },
  });
  const renamed = { ...model, displayName: 'Even newer name', observationRevision: 4 };
  const newer = applyAgentDiagnosticUpdate(latest, renamed, 'registry');
  expect(applyAgentRegistryChange(newer, saved, target.agentType, initial.agents[0])?.agents[0]).toBe(renamed);
});

it('rejects late A → B → A checks and admits a re-resolved launch with an older clock', () => {
  const registry = structuredClone(mockAgentRegistry);
  const agent = registry.agents[0];
  agent.launchGeneration = 3;
  agent.diagnostic = { status: 'healthy', available: true, checkedAt: '100Z' };
  const firstA = {
    ...agent, launchGeneration: 1, observationRevision: 2, modelBoundCatalogs: { old: [] },
    diagnostic: { status: 'unhealthy', available: false, checkedAt: '200Z' },
  };
  expect(applyAgentDiagnosticUpdate(registry, firstA)).toBe(registry);
  expect(applyAgentModelConfigUpdate(registry, { agent: firstA, modelId: 'old' })?.agents[0]).toBe(agent);
  const resolved = { ...firstA, launchGeneration: 4, diagnostic: { ...firstA.diagnostic, checkedAt: '99Z' } };
  expect(applyAgentDiagnosticUpdate(registry, resolved)?.agents[0]).toMatchObject({
    launchGeneration: 4, diagnostic: resolved.diagnostic,
  });
  expect(applyAgentDiagnosticUpdate(registry, { ...resolved, args: ['another'] })).toBe(registry);
});

it('admits a result from the same launch after display and Skills edits without overwriting those edits', () => {
  const registry = structuredClone(mockAgentRegistry);
  const agent = registry.agents[0];
  agent.diagnostic = null;
  const result = { ...agent, observationRevision: 2, diagnostic: { status: 'healthy', available: true, checkedAt: '102Z' },
    modelBoundCatalogs: { updated: [] } };
  agent.displayName = 'Updated label';
  agent.iconKey = 'updated-icon';
  agent.primaryAgentDir = 'new-directory';
  agent.compatibleAgentDirs = ['new-skill-dir'];
  expect(applyAgentDiagnosticUpdate(registry, result)?.agents[0]).toMatchObject({
    displayName: 'Updated label', iconKey: 'updated-icon', primaryAgentDir: 'new-directory',
    compatibleAgentDirs: ['new-skill-dir'], diagnostic: result.diagnostic,
  });
  expect(applyAgentModelConfigUpdate(registry, { agent: result, modelId: 'updated' })?.agents[0])
    .toMatchObject({ displayName: 'Updated label', modelBoundCatalogs: { updated: [] } });
});

it('parses CLI and desktop timestamps but orders late responses by observation revision', () => {
  const registry = structuredClone(mockAgentRegistry);
  const agent = registry.agents[0];
  agent.diagnostic = { status: 'healthy', available: true, checkedAt: '2026-03-04T05:06:07.000Z' };
  const stale = { ...agent, diagnostic: { status: 'unhealthy', available: false, checkedAt: '2026-03-03T05:06:07Z' } };
  expect(applyAgentDiagnosticUpdate(registry, stale)).toBe(registry);
  const cli = { ...agent, observationRevision: 2 };
  agent.diagnostic = { status: 'unhealthy', available: false, checkedAt: '1700000000Z' };
  expect(parseTimestamp(agent.diagnostic.checkedAt)?.getTime()).toBe(1700000000000);
  expect(parseTimestamp(cli.diagnostic?.checkedAt)?.getTime()).toBe(Date.parse('2026-03-04T05:06:07Z'));
  expect(applyAgentDiagnosticUpdate(registry, cli)?.agents[0].diagnostic?.available).toBe(true);
});

it('applies cache repair transitions without accepting diagnostics from a different launch', () => {
  const registry = structuredClone(mockAgentRegistry);
  const agent = registry.agents[0];
  agent.cacheRepairAvailable = false;
  agent.diagnostic = { status: 'healthy', available: true, checkedAt: '100Z' };
  const failed = {
    ...agent, observationRevision: 2, cacheRepairAvailable: true,
    diagnostic: { status: 'unhealthy', available: false, checkedAt: '101Z' },
  };
  const result = applyAgentDiagnosticUpdate(registry, failed)!;
  expect(result.agents[0]).toBe(failed);
  expect(result.agents[1]).toBe(registry.agents[1]);
  const recovered = { ...agent, observationRevision: 3, diagnostic: { ...agent.diagnostic, checkedAt: '102Z' } };
  const next = applyAgentDiagnosticUpdate(result, recovered)!;
  expect(next.agents[0]).toBe(recovered);
  expect(applyAgentDiagnosticUpdate(next, failed)).toBe(next);
  expect(applyAgentDiagnosticUpdate(result, { ...recovered, args: ['changed'] })).toBe(result);
});

it('merges only the probed model and rejects stale configuration or newer live observations', () => {
  const registry = structuredClone(mockAgentRegistry);
  const agent = registry.agents[0];
  agent.modelBoundCatalogs = { existing: [] };
  const incoming = { ...agent, observationRevision: 2, modelBoundCatalogs: { target: [] } };
  const update = { agent: incoming, modelId: 'target' };
  const next = applyAgentModelConfigUpdate(registry, update)!;
  expect(next.agents[0].modelBoundCatalogs).toEqual({ existing: [], target: [] });
  expect(next.agents[1]).toBe(registry.agents[1]);
  expect(applyAgentModelConfigUpdate(next, update)?.agents[0]).toBe(next.agents[0]);
  expect(applyAgentModelConfigUpdate(registry, { ...update, agent: { ...incoming, command: 'changed' } })?.agents[0]).toBe(agent);
});

it('updates only the matching agent and rejects diagnostics for an old configuration', () => {
  const registry = structuredClone(mockAgentRegistry);
  registry.agents[0].diagnostic = null;
  const update = { ...registry.agents[0], observationRevision: 2, diagnostic: { status: 'healthy', available: true, checkedAt: '100Z', error: null } };
  const next = applyAgentDiagnosticUpdate(registry, update)!;
  expect(next.agents[0]).toBe(update);
  expect(next.catalog).toBe(registry.catalog);
  expect(next.agents[1]).toBe(registry.agents[1]);
  expect(applyAgentDiagnosticUpdate(next, { ...update, observationRevision: 3, command: 'old-command' })).toBe(next);
  expect(applyAgentDiagnosticUpdate(next, { ...update, observationRevision: 1, diagnostic: { ...update.diagnostic, checkedAt: '99Z' } })).toBe(next);
});

it('applies a later modelBoundCatalogs observation without a newer doctor timestamp', () => {
  const registry = structuredClone(mockAgentRegistry);
  registry.agents[0] = {
    ...registry.agents[0],
    diagnostic: { status: 'healthy', available: true, checkedAt: '100Z', error: null },
    modelBoundCatalogs: {
      grok: [{ id: 'fast', category: 'model_config', name: 'Fast', options: [{ value: 'true', name: 'On' }] }],
    },
  };
  const update = {
    ...registry.agents[0],
    observationRevision: 2,
    modelBoundCatalogs: {
      grok: [{ id: 'fast', category: 'model_config', name: 'Fast', options: [{ value: 'true', name: 'On' }] }],
      luna: [{ id: 'context', category: 'model_config', name: 'Context', options: [{ value: '1m', name: '1M' }] }],
    },
  };

  expect(applyAgentDiagnosticUpdate(registry, update)?.agents[0].modelBoundCatalogs).toEqual(update.modelBoundCatalogs);
});
