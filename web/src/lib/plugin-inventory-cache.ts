import { useCallback, useSyncExternalStore } from 'react';
import { listInstalledPlugins } from '@/api';
import type { InstalledPluginVm } from '@/types';
import { BoundedLruCache } from './bounded-lru-cache';
import { RefreshSingleFlight } from './refresh-single-flight';

type Scope = string | null;
type Inventory =
  | { state: 'loading'; plugins?: InstalledPluginVm[]; request: Promise<InstalledPluginVm[] | null> }
  | { state: 'ready'; plugins: InstalledPluginVm[] }
  | { state: 'error'; plugins?: InstalledPluginVm[]; error: unknown };

// A scan owns its slot until it settles, even while hidden. Completion must
// not promote a hidden scope ahead of a more recently visited one.
const MAX_SCOPES = 8;
const inventories = new BoundedLruCache<Scope, { snapshot: Inventory }>(MAX_SCOPES);
const scans = new RefreshSingleFlight();
const subscribers = new Map<Scope, Set<() => void>>();

function publish(scope: Scope, snapshot: Inventory) {
  const slot = inventories.peek(scope);
  if (slot) slot.snapshot = snapshot;
  else inventories.set(scope, { snapshot });
  subscribers.get(scope)?.forEach(notify => notify());
}

function scan(scope: Scope, refresh = false, removed?: Pick<InstalledPluginVm, 'source' | 'pluginId'>) {
  const existing = inventories.peek(scope)?.snapshot;
  // A trailing read may outlive the view that requested it. In that case
  // discard the invalidated result without starting another IPC.
  const result = scans.run<InstalledPluginVm[] | null>(JSON.stringify(scope), () => (
    subscribers.has(scope) ? listInstalledPlugins(scope) : Promise.resolve(null)
  ), refresh);
  if (!removed && existing?.state === 'loading' && existing.request === result) return;
  // A confirmed removal must not reappear from the last-good snapshot on refresh failure.
  const plugins = removed ? existing?.plugins?.filter(p =>
    p.source !== removed.source || p.pluginId !== removed.pluginId) : existing?.plugins;
  const pending: Inventory = { state: 'loading', plugins, request: result };
  publish(scope, pending);
  const settle = (snapshot: Inventory | null) => {
    if (inventories.peek(scope)?.snapshot !== pending) return;
    if (snapshot) publish(scope, snapshot);
    else inventories.delete(scope);
    fillSlots();
  };
  void result.then(
    next => settle(next === null ? null : { state: 'ready', plugins: next }),
    error => settle(subscribers.has(scope) ? { state: 'error', plugins, error } : null),
  );
}

// Live subscriptions are the only waiting demand; leaving a scope removes
// it immediately. Never evict a visible list or forget a non-cancellable IPC.
function fillSlots() {
  for (const scope of subscribers.keys()) {
    if (inventories.peek(scope)) continue;
    if (inventories.size === MAX_SCOPES) {
      const oldest = inventories.keys().find(key =>
        !subscribers.has(key) && inventories.peek(key)?.snapshot.state !== 'loading');
      if (oldest === undefined) return;
      inventories.delete(oldest);
    }
    scan(scope);
  }
}

/** A project includes global sources. Only mounted consumers rescan immediately. */
export function invalidatePluginInventory(changedProjectId: Scope, removed?: Pick<InstalledPluginVm, 'source' | 'pluginId'>) {
  for (const scope of inventories.keys()) {
    if (changedProjectId !== null && changedProjectId !== scope) continue;
    if (subscribers.has(scope) || inventories.peek(scope)?.snapshot.state === 'loading') scan(scope, true, removed);
    else inventories.delete(scope);
  }
}

export function usePluginInventory(scope: Scope) {
  const subscribe = useCallback((notify: () => void) => {
    const listeners = subscribers.get(scope) ?? new Set<() => void>();
    subscribers.set(scope, listeners);
    listeners.add(notify);
    if (!inventories.get(scope)) fillSlots();
    return () => {
      listeners.delete(notify);
      if (listeners.size) return;
      subscribers.delete(scope);
      const released = inventories.peek(scope)?.snapshot;
      if (!released || released.state === 'loading') return;
      if (released.state === 'error') inventories.delete(scope);
      // Other waiting subscribers can be leaving in this same React commit.
      if (subscribers.size) queueMicrotask(fillSlots);
    };
  }, [scope]);
  return useSyncExternalStore(subscribe, () => inventories.peek(scope)?.snapshot);
}
