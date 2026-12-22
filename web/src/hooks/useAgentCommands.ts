import { useEffect, useMemo, useState } from 'react';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { getAgentCommandCatalog } from '@/api';
import { isTauriRuntime } from '@/api/shared';
import { AGENT_COMMANDS_UPDATED_EVENT } from '@/lib/app-events';
import { agentComposerCatalog } from '@/lib/slash-command';
import type { AcpCommandCatalogVm, AcpCommandItemVm } from '@/types';

const EMPTY_AGENT_COMMANDS: readonly AcpCommandItemVm[] = [];
type CatalogUpdate = { agentType?: string; projectId?: string; workspacePath?: string };
type CatalogSnapshot = { status: 'loading' | 'ready' | 'error'; catalog: AcpCommandCatalogVm | null };
type Subscription = {
  listeners: Set<(snapshot: CatalogSnapshot) => void>;
  snapshot: CatalogSnapshot;
  running: boolean;
  pending: boolean;
  scheduled: boolean;
  refresh: () => void;
};
// Entries exist only while a scope is mounted; consumers share work, not an unbounded cache.
const subscriptions = new Map<string, Subscription>();

function subscribe(key: string, agentType: string, workspacePath: string,
  listener: (snapshot: CatalogSnapshot) => void) {
  let entry = subscriptions.get(key);
  if (!entry) {
    const created: Subscription = { listeners: new Set(), snapshot: { status: 'loading', catalog: null },
      running: false, pending: false, scheduled: false, refresh: () => {} };
    created.refresh = () => {
      if (created.scheduled) return;
      created.scheduled = true;
      queueMicrotask(async () => {
        created.scheduled = false;
        if (subscriptions.get(key) !== created) return;
        if (created.running) { created.pending = true; return; }
        created.running = true;
        try {
          const catalog = await getAgentCommandCatalog(agentType, workspacePath);
          if (subscriptions.get(key) !== created) return;
          created.snapshot = { status: 'ready', catalog };
          for (const notify of created.listeners) notify(created.snapshot);
        } catch {
          // Background failure retains the last successful projection.
          if (subscriptions.get(key) !== created || created.snapshot.status === 'ready') return;
          created.snapshot = { status: 'error', catalog: null };
          for (const notify of created.listeners) notify(created.snapshot);
        } finally {
          created.running = false;
          if (created.pending) { created.pending = false; created.refresh(); }
        }
      });
    };
    entry = created;
    subscriptions.set(key, entry);
    entry.refresh();
  }
  entry.listeners.add(listener);
  listener(entry.snapshot);
  const current = entry;
  return { entry, release: () => {
    current.listeners.delete(listener);
    if (!current.listeners.size && subscriptions.get(key) === current) subscriptions.delete(key);
  } };
}

export function useAgentCommands(
  agentType: string | null | undefined,
  workspacePath: string | null | undefined,
  sessionCommands?: readonly unknown[] | null,
) {
  const requestKey = agentType?.trim() && workspacePath?.trim()
    ? JSON.stringify([agentType.trim(), workspacePath.trim()])
    : null;
  const [snapshot, setSnapshot] = useState<(CatalogSnapshot & { key: string }) | null>(null);
  useEffect(() => {
    if (!requestKey || !agentType || !workspacePath) return;
    const lease = subscribe(requestKey, agentType, workspacePath,
      result => setSnapshot({ key: requestKey, ...result }));
    let disposed = false;
    let unlisten: UnlistenFn | null = null;
    if (isTauriRuntime()) void listen<CatalogUpdate>(AGENT_COMMANDS_UPDATED_EVENT, ({ payload }) => {
      if (disposed || (payload.agentType && payload.agentType !== agentType)
        || (payload.workspacePath && payload.workspacePath !== workspacePath)
        || (payload.projectId && lease.entry.snapshot.catalog && payload.projectId !== lease.entry.snapshot.catalog.projectId)) return;
      lease.entry.refresh();
    }).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    });
    return () => {
      disposed = true;
      unlisten?.();
      lease.release();
    };
  }, [requestKey, agentType, workspacePath]);

  const catalog = snapshot?.key === requestKey ? snapshot?.catalog : null;
  const nativeCommands = sessionCommands ?? catalog?.acpCommands ?? catalog?.commands ?? EMPTY_AGENT_COMMANDS;
  const scannedSkillCommands = catalog?.skillCommands ?? EMPTY_AGENT_COMMANDS;
  const { commands, skills, executableCommands } = useMemo(
    () => agentComposerCatalog(agentType, nativeCommands, scannedSkillCommands),
    [agentType, nativeCommands, scannedSkillCommands],
  );

  return {
    catalogKey: requestKey,
    commands,
    executableCommands,
    skills,
    status: !requestKey ? 'idle' : snapshot?.key === requestKey ? snapshot.status : 'loading',
  };
}
