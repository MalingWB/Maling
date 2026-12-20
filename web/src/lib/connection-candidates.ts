import { useEffect, useSyncExternalStore } from 'react';
import { listServerConnections } from '@/api';
import type { ServerConnectionVm } from '@/types';

const listeners = new Set<() => void>();
const empty: ServerConnectionVm[] = [];
let rows = empty;
let loaded = false;
let pending: Promise<void> | undefined;
let invalidated = false;
let channel: BroadcastChannel | undefined;
const writes = new Map<string, ServerConnectionVm | null>();

function publish(next: ServerConnectionVm[]) {
  const names = new Map(next.map(row => [row.id, row.name]));
  rows = next.map(row => {
    if (!row.jumpRef || !names.has(row.jumpRef)) return row;
    const jumpLabel = names.get(row.jumpRef);
    return row.jumpLabel === jumpLabel && !row.jumpMissing ? row : { ...row, jumpLabel, jumpMissing: false };
  });
  listeners.forEach(notify => notify());
}

export function changeCandidate(id: string, value: ServerConnectionVm | null) {
  if (pending) writes.set(id, value);
  const next = rows.filter(row => row.id !== id);
  if (value) next.push(value);
  publish(next);
  channel?.postMessage('changed');
}

export function refreshCandidates(): Promise<void> {
  if (pending) return pending;
  pending = listServerConnections().then(list => {
    if (invalidated) return;
    const next = list.filter(row => !writes.has(row.id));
    for (const value of writes.values()) if (value) next.push(value);
    loaded = true;
    publish(next);
  }).finally(() => {
    pending = undefined;
    writes.clear();
    const reload = invalidated;
    invalidated = false;
    releaseIfUnused();
    if (reload && listeners.size) return refreshCandidates();
  });
  return pending;
}

export function ensureCandidates(): Promise<void> {
  return loaded ? Promise.resolve() : refreshCandidates();
}

function releaseIfUnused() {
  if (listeners.size) return;
  channel?.close();
  channel = undefined;
  if (pending) invalidated = true;
  loaded = false;
  rows = empty;
}

function subscribe(notify: () => void) {
  if (!channel && typeof BroadcastChannel !== 'undefined') {
    // Same-origin WebViews share only invalidations. Never send connection details.
    channel = new BroadcastChannel('maling:connections');
    channel.onmessage = ({ data }) => {
      if (data !== 'changed') return;
      if (pending) invalidated = true;
      else void refreshCandidates().catch(() => { loaded = false; });
    };
  }
  listeners.add(notify);
  return () => {
    listeners.delete(notify);
    if (!listeners.size) queueMicrotask(releaseIfUnused);
  };
}
const inactive = () => () => {};
export function useConnectionCandidates(enabled: boolean, autoLoad = true) {
  useEffect(() => {
    if (enabled && autoLoad) void ensureCandidates().catch(() => {});
  }, [enabled, autoLoad]);
  return useSyncExternalStore(enabled ? subscribe : inactive, () => enabled ? rows : empty);
}
