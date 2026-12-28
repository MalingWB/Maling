import { useCallback, useEffect, useMemo, useState } from 'react';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { cancelAgentProbe, getAgentCommandCatalog, probeAgent } from '@/api';
import { isTauriRuntime } from '@/api/shared';
import { AGENT_COMMANDS_UPDATED_EVENT } from '@/lib/app-events';
import { mergeSlashCommandSources } from '@/lib/slash-command';
import { normalizeWorkspacePath, sameWorkspacePath } from '@/lib/workspace-root';
import type { AcpCommandCatalogVm, AcpCommandItemVm, AgentProbeOutcome } from '@/types';

const EMPTY_COMMANDS: readonly AcpCommandItemVm[] = [];
type CatalogUpdate = { agentType?: string; projectId?: string; workspacePath?: string; skillsOnly?: boolean; invalidated?: boolean };
type Snapshot = {
  catalog: AcpCommandCatalogVm | null;
  status: 'idle' | 'checking' | 'failed';
  error?: unknown;
  readError?: unknown;
  missing: boolean;
  loadingSkills: boolean;
};

type Scope = { key: string; agentType: string; workspacePath: string; projectId?: string };
const subscriptions = new Map<string, ReturnType<typeof createSubscription>>();

// One mounted scope owns one event subscription, one outstanding read and at most
// one trailing read. Only a live menu intent can issue a probe.
function createSubscription({ key, agentType, workspacePath, projectId }: Scope) {
  const listeners = new Set<(snapshot: Snapshot) => void>();
  let catalog: AcpCommandCatalogVm | null = null;
  let revision = 0;
  // A pending ACP read survives menu close, even if it had been coalesced
  // with a Skills scan. A Skills-only scan belongs to the open menus.
  let pendingCatalog = false;
  let pendingSkills = false;
  let reading = false;
  let loadingSkills = false;
  let readError: unknown;
  let probeFailure: unknown;
  let missing = false;
  let requestId: string | undefined;
  let menuCount = 0;
  let demandCount = 0;
  let nextProbe: 'menu' | 'retry' | undefined;
  let unlisten: UnlistenFn | undefined;

  function publish() {
    const error = readError ?? probeFailure;
    const snapshot: Snapshot = {
      catalog, error, readError, missing, loadingSkills,
      status: requestId || nextProbe ? 'checking' : error ? 'failed' : 'idle',
    };
    for (const notify of listeners) notify(snapshot);
  }

  function complete(id: string, result: AgentProbeOutcome) {
    if (requestId !== id) return;
    requestId = undefined;
    // A newly validated launch can expose a saved catalog without publishing
    // an event. Skip the lightweight read if an event already supplied it.
    if ((result.status === 'updated' || result.status === 'unchanged') && catalog?.acpCommands == null) refresh(false);
    if (result.status === 'failed') probeFailure = result.error ?? result;
    missing = result.status === 'missing' || result.status === 'skipped';
    publish();
  }

  function checkIfNeeded() {
    if (!nextProbe || !demandCount || requestId || (!catalog && !readError)) return;
    const reason = nextProbe;
    nextProbe = undefined;
    if (readError || catalog?.acpCommands !== null) return;
    const id = crypto.randomUUID();
    requestId = id;
    missing = false;
    probeFailure = undefined;
    void probeAgent(agentType, id, reason, projectId ?? catalog.projectId, workspacePath)
      .then(outcome => complete(id, outcome), error => complete(id, { status: 'failed', error }));
  }

  async function read() {
    if (!listeners.size || (!pendingCatalog && !pendingSkills)) {
      reading = false;
      return;
    }
    const current = revision;
    const includeSkills = pendingSkills;
    pendingCatalog = pendingSkills = false;
    try {
      const result = await getAgentCommandCatalog(agentType, workspacePath, projectId, includeSkills);
      if (!listeners.size || revision !== current) return;
      if (result.agentType !== agentType || (projectId && projectId !== result.projectId)) {
        throw { code: 'agent.command-scope-mismatch', params: {} };
      }
      catalog = !includeSkills && catalog
        ? { ...result, skillCommands: catalog.skillCommands }
        : result;
      readError = undefined;
      if (catalog.acpCommands !== null) {
        probeFailure = undefined;
        missing = false;
      }
    } catch (error) {
      if (revision === current) readError = error;
    } finally {
      if (listeners.size) {
        if (includeSkills && !pendingSkills) loadingSkills = false;
        checkIfNeeded();
        publish();
        if (pendingCatalog || pendingSkills) queueMicrotask(read);
        else reading = false;
      }
    }
  }

  function refresh(includeSkills: boolean) {
    if (includeSkills) {
      if (!menuCount) return;
      pendingSkills = true;
    } else pendingCatalog = true;
    if (reading) return;
    reading = true;
    queueMicrotask(read);
  }

  function cancel() {
    nextProbe = undefined;
    const id = requestId;
    requestId = undefined;
    if (id) void cancelAgentProbe(id).catch(() => console.warn('Failed to release Agent menu probe'));
  }

  function menu(needsProbe: boolean) {
    // Always show a lightweight read first. Skills must never hold up available commands.
    if (++menuCount === 1) {
      loadingSkills = true;
      if (!catalog && pendingCatalog) queueMicrotask(() => refresh(true));
      else refresh(true);
    }
    if (needsProbe && ++demandCount === 1) {
      nextProbe = 'menu';
      checkIfNeeded();
    }
    publish();
    return () => {
      if (--menuCount === 0) {
        pendingSkills = false;
        loadingSkills = false;
      }
      if (needsProbe && --demandCount === 0) cancel();
      publish();
    };
  }

  function retry() {
    if (requestId || !menuCount) return;
    if (demandCount) nextProbe = 'retry';
    if (readError) {
      loadingSkills = true;
      refresh(true);
    } else {
      checkIfNeeded();
    }
    publish();
  }

  if (isTauriRuntime()) void listen<CatalogUpdate>(AGENT_COMMANDS_UPDATED_EVENT, ({ payload }) => {
    const owner = projectId ?? catalog?.projectId;
    if (!listeners.size || (payload.agentType && payload.agentType !== agentType)
      || (payload.workspacePath && !sameWorkspacePath(payload.workspacePath, workspacePath))
      || (payload.projectId && owner && payload.projectId !== owner)) return;
    if (payload.invalidated) {
      revision++;
      cancel();
      catalog = null;
      readError = probeFailure = undefined;
      missing = false;
      publish();
    }
    if (payload.invalidated || !payload.skillsOnly) refresh(false);
    if (payload.skillsOnly || payload.invalidated) refresh(true);
  }).then(stop => {
    if (listeners.size) unlisten = stop;
    else stop();
  }).catch(error => { readError = error; publish(); });

  refresh(false);
  return {
    menu, retry,
    subscribe(listener: (snapshot: Snapshot) => void) {
      listeners.add(listener);
      publish();
      return () => {
        listeners.delete(listener);
        if (listeners.size) return;
        unlisten?.();
        cancel();
        subscriptions.delete(key);
      };
    },
  };
}

export function useAgentCommands(
  agentType: string | null | undefined,
  workspacePath: string | null | undefined,
  sessionCommands?: readonly unknown[] | null,
  projectId?: string | null,
) {
  const key = agentType?.trim() && workspacePath?.trim()
    ? JSON.stringify([agentType.trim(), projectId, normalizeWorkspacePath(workspacePath)])
    : null;
  const [current, setCurrent] = useState<{ key: string; snapshot: Snapshot } | null>(null);
  // Use the same identity as the menu. Keep the first path spelling for IPC
  // until the normalized scope changes, including under Strict Mode.
  useEffect(() => {
    if (!key || !agentType || !workspacePath) return;
    let entry = subscriptions.get(key);
    if (!entry) {
      entry = createSubscription({ key, agentType, workspacePath, projectId: projectId ?? undefined });
      subscriptions.set(key, entry);
    }
    return entry.subscribe(snapshot => setCurrent({ key, snapshot }));
  }, [key]);

  const snapshot = current?.key === key ? current?.snapshot : undefined;
  const native = sessionCommands ?? snapshot?.catalog?.acpCommands;
  const skills = snapshot?.catalog?.skillCommands ?? EMPTY_COMMANDS;
  const commands = useMemo(() => mergeSlashCommandSources(native, EMPTY_COMMANDS), [native]);
  const retry = useCallback(() => { if (key) subscriptions.get(key)?.retry(); }, [key]);
  const hasSessionCommands = sessionCommands != null;
  const status: Snapshot['status'] = hasSessionCommands
    ? snapshot?.readError ? 'failed' : 'idle'
    : snapshot?.status ?? 'idle';

  return {
    catalogKey: key,
    hasSessionCommands,
    commands,
    skills,
    status,
    error: hasSessionCommands ? snapshot?.readError : snapshot?.error,
    missing: !native && snapshot?.missing,
    loadingSkills: snapshot?.loadingSkills,
    retry,
  };
}

// The + menu and drafts containing inline Skills need local sources, never an ACP probe.
export function useSkillCatalog(key: string | null | undefined, active: boolean) {
  useEffect(() => {
    if (!key || !active) return;
    let disposed = false;
    let release: (() => void) | undefined;
    // Child effects run before the composer has subscribed to its new scope.
    queueMicrotask(() => {
      if (!disposed) release = subscriptions.get(key)?.menu(false);
    });
    return () => { disposed = true; release?.(); };
  }, [key, active]);
}

export function useCommandMenuProbe(result: ReturnType<typeof useAgentCommands> | undefined, open: boolean) {
  const key = result?.catalogKey;
  const hasSessionCommands = result?.hasSessionCommands;
  useEffect(() => {
    if (!key || !open) return;
    return subscriptions.get(key)?.menu(!hasSessionCommands);
  }, [key, open, hasSessionCommands]);
}
