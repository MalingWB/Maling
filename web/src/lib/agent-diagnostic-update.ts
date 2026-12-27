import type { AgentRegistryVm, ManagedAgentVm } from '@/types';

export const AGENT_MODEL_CONFIG_UPDATED_EVENT = 'gold-band:agent-model-config-updated';
export type AgentModelConfigUpdate = { agent: ManagedAgentVm; modelId: string };

function isObservationRevision(value?: number): value is number {
  return value != null && Number.isSafeInteger(value) && value > 0;
}

export function applyAgentModelConfigUpdate(current: AgentRegistryVm | null, update: AgentModelConfigUpdate) {
  if (!current) return current;
  const catalog = update.agent.modelBoundCatalogs?.[update.modelId];
  if (!catalog) return current;
  return applyAgentDiagnosticUpdate(current, update.agent, 'model');
}

function sameLaunchFields(a: ManagedAgentVm, b: ManagedAgentVm) {
  return a.agentType === b.agentType && a.command === b.command && a.executablePath === b.executablePath
    && a.args.length === b.args.length && a.args.every((arg, i) => arg === b.args[i])
    && a.env.length === b.env.length && a.env.every(({ key, value }, i) => key === b.env[i].key && value === b.env[i].value);
}

function samePreferences(a: ManagedAgentVm, b: ManagedAgentVm) {
  return a.displayName === b.displayName && a.iconKey === b.iconKey
    && a.primaryAgentDir === b.primaryAgentDir && a.projectPrimaryAgentDir === b.projectPrimaryAgentDir
    && a.compatibleAgentDirs.length === b.compatibleAgentDirs.length
    && a.compatibleAgentDirs.every((dir, i) => dir === b.compatibleAgentDirs[i])
    && a.supportsSystemPrompt === b.supportsSystemPrompt
    && a.externalSessionSyncSupported === b.externalSessionSyncSupported
    && a.externalSessionSyncEnabled === b.externalSessionSyncEnabled;
}

function projectObservation(settings: ManagedAgentVm, observed: ManagedAgentVm) {
  if (samePreferences(settings, observed)) return observed;
  return {
    ...settings,
    observationRevision: observed.observationRevision,
    launchGeneration: observed.launchGeneration,
    diagnostic: observed.diagnostic,
    cacheRepairAvailable: observed.cacheRepairAvailable,
    supportedModes: observed.supportedModes,
    supportedModels: observed.supportedModels,
    configOptions: observed.configOptions,
    modelBoundCatalogs: observed.modelBoundCatalogs,
    mcpHttpSupported: observed.mcpHttpSupported,
    mcpSseSupported: observed.mcpSseSupported,
  };
}

function configuredCatalog(registry: AgentRegistryVm, agents: ManagedAgentVm[]) {
  const ids = new Set(agents.map(agent => agent.agentType));
  return registry.catalog.map(entry => {
    const configured = ids.has(entry.agentType);
    return entry.configured === configured ? entry : { ...entry, configured };
  });
}

// A single row can establish presence, never absence. Keep the last full
// snapshot's revision as the removal boundary instead of retaining tombstones.
export function applyAgentRegistryChange(
  current: AgentRegistryVm | null, next: AgentRegistryVm, target: string, edited?: ManagedAgentVm,
) {
  if (!isObservationRevision(next.observationRevision)) return current;
  if (!current) return next;
  const revision = next.observationRevision;
  if (current.observationRevision != null && revision <= current.observationRevision) return current;
  const rows = new Map(next.agents.map(agent => [agent.agentType, agent]));
  for (const previous of current.agents) {
    const saved = rows.get(previous.agentType);
    const sameLaunch = saved && previous.launchGeneration === saved.launchGeneration && sameLaunchFields(previous, saved);
    if ((previous.observationRevision ?? 0) > revision) {
      // A targeted check leaves preferences untouched. Apply the edit only if
      // no newer registry event has changed them while the form was saving.
      const applyEdit = previous.agentType === target && edited && sameLaunch && samePreferences(previous, edited);
      rows.set(previous.agentType, applyEdit && saved ? projectObservation(saved, previous) : previous);
    } else if (saved && ((previous.launchGeneration ?? 0) > (saved.launchGeneration ?? 0)
      || (previous.agentType !== target && sameLaunch && samePreferences(previous, saved)))) {
      rows.set(previous.agentType, previous);
    }
  }
  const agents = [...rows.values()];
  return { ...next, agents, catalog: configuredCatalog(next, agents) };
}

export function applyAgentDiagnosticUpdate(
  current: AgentRegistryVm | null,
  incoming: ManagedAgentVm,
  source: 'request' | 'registry' | 'model' = 'request',
) {
  if (!current || !isObservationRevision(incoming.observationRevision)) return current;
  const index = current.agents.findIndex(agent => agent.agentType === incoming.agentType);
  if (index < 0) {
    if (source !== 'registry' || current.observationRevision == null || incoming.observationRevision <= current.observationRevision) return current;
    const agents = [...current.agents, incoming];
    return { ...current, agents, catalog: configuredCatalog(current, agents) };
  }
  const previous = current.agents[index];
  const generation = incoming.launchGeneration ?? 0;
  const currentGeneration = previous.launchGeneration ?? 0;
  if (generation < currentGeneration || incoming.observationRevision <= (previous.observationRevision ?? 0)) return current;
  // Only an event from the committed registry may introduce a new launch.
  // A targeted check cannot change which command the user has configured.
  if ((source !== 'registry' || generation === currentGeneration) && !sameLaunchFields(previous, incoming)) return current;
  if (source === 'model' && generation === currentGeneration && previous.modelBoundCatalogs) {
    incoming = { ...incoming, modelBoundCatalogs: { ...previous.modelBoundCatalogs, ...incoming.modelBoundCatalogs } };
  }
  const agents = [...current.agents];
  agents[index] = source === 'registry' ? incoming : projectObservation(previous, incoming);
  return { ...current, agents };
}
