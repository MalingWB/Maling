import { useSyncExternalStore } from 'react';
import { getExternalAppPreferences, listExternalApps, openWithExternalApp } from '@/api';
import { EXTERNAL_APPS_SETTINGS_SECTION_ID } from '@/components/settings/ExternalAppsSettings';
import { requestNavigation } from '@/lib/navigation-request';
import type { ExternalAppEntryVm, ExternalAppPreferencesVm, OpenWithExternalAppInput } from '@/types';

/** "自定义…" lands on the settings page's 外部应用 section, where custom commands are managed. */
export function openExternalAppSettings() {
  requestNavigation({ page: 'settings' }, EXTERNAL_APPS_SETTINGS_SECTION_ID);
}

/** Icons shown inline in a menu row before the `⋯` overflow (overflow included in the count). */
export const MAX_INLINE_APPS = 6;
const LAST_USED_STORAGE_KEY = 'gold-band:external-apps-last-used';
const LAST_USED_SCHEMA_VERSION = 1;
/** Mirrors the Rust detection cache TTL; re-fetching sooner only re-reads the same cache. */
const ENTRIES_TTL_MS = 60_000;

export interface ExternalAppsSnapshot {
  status: 'idle' | 'loading' | 'ready' | 'error';
  entries: readonly ExternalAppEntryVm[];
  preferences: ExternalAppPreferencesVm;
  lastUsedAppId: string | null;
  error: string | null;
}

type Listener = () => void;

const EMPTY_PREFERENCES: ExternalAppPreferencesVm = { hidden: [], order: [], custom: [] };

function readLastUsed(): string | null {
  try {
    const raw = typeof localStorage === 'undefined' ? null : localStorage.getItem(LAST_USED_STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as { schemaVersion?: number; appId?: unknown };
    return parsed.schemaVersion === LAST_USED_SCHEMA_VERSION && typeof parsed.appId === 'string' ? parsed.appId : null;
  } catch {
    return null;
  }
}

function writeLastUsed(appId: string): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(LAST_USED_STORAGE_KEY, JSON.stringify({ schemaVersion: LAST_USED_SCHEMA_VERSION, appId }));
    }
  } catch {
    // Storage can be unavailable; the in-memory choice still orders this session.
  }
}

/** Apps a menu should offer: detected, not hidden, last-used first, then the user's order, then catalog order. */
export function orderExternalApps(
  entries: readonly ExternalAppEntryVm[],
  preferences: ExternalAppPreferencesVm,
  lastUsedAppId: string | null,
): ExternalAppEntryVm[] {
  const rank = new Map(preferences.order.map((id, index) => [id, index]));
  const visible = entries.filter((entry) => entry.available && !entry.hidden);
  return visible
    .map((entry, index) => ({ entry, index }))
    .sort((left, right) => {
      const lastUsed = Number(right.entry.id === lastUsedAppId) - Number(left.entry.id === lastUsedAppId);
      if (lastUsed !== 0) return lastUsed;
      const leftRank = rank.get(left.entry.id);
      const rightRank = rank.get(right.entry.id);
      if (leftRank !== undefined && rightRank !== undefined) return leftRank - rightRank;
      if (leftRank !== undefined) return -1;
      if (rightRank !== undefined) return 1;
      return left.index - right.index;
    })
    .map(({ entry }) => entry);
}

/** The last inline slot is always the overflow trigger, which also hosts the default app and customize entries. */
export function splitInlineApps(ordered: readonly ExternalAppEntryVm[], max = MAX_INLINE_APPS): { inline: ExternalAppEntryVm[]; overflow: ExternalAppEntryVm[] } {
  const inlineCount = Math.max(1, max - 1);
  return { inline: ordered.slice(0, inlineCount), overflow: ordered.slice(inlineCount) };
}

class ExternalAppsStore {
  private snapshot: ExternalAppsSnapshot = {
    status: 'idle', entries: [], preferences: EMPTY_PREFERENCES, lastUsedAppId: readLastUsed(), error: null,
  };
  private listeners = new Set<Listener>();
  private inflight: Promise<ExternalAppsSnapshot> | null = null;
  private loadedAt = 0;

  subscribe = (listener: Listener): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  getSnapshot = (): ExternalAppsSnapshot => this.snapshot;

  private publish(next: ExternalAppsSnapshot): void {
    this.snapshot = next;
    for (const listener of this.listeners) listener();
  }

  /** Single-flight load shared by every menu; repeated calls within the TTL re-read the same snapshot. */
  ensure(force = false): Promise<ExternalAppsSnapshot> {
    // A settled snapshot (ready or error) is reused for the TTL so a failing detector is not
    // re-run on every menu open; `refresh()` forces a new detection.
    if (!force && this.loadedAt > 0 && this.snapshot.status !== 'loading' && Date.now() - this.loadedAt < ENTRIES_TTL_MS) {
      return Promise.resolve(this.snapshot);
    }
    if (this.inflight) return this.inflight;
    this.publish({ ...this.snapshot, status: 'loading', error: null });
    this.inflight = (async () => {
      try {
        const [entries, preferences] = await Promise.all([listExternalApps(force), getExternalAppPreferences()]);
        const next: ExternalAppsSnapshot = { status: 'ready', entries, preferences, lastUsedAppId: this.snapshot.lastUsedAppId, error: null };
        this.loadedAt = Date.now();
        this.publish(next);
        return next;
      } catch (error) {
        const code = (error as { code?: string } | null)?.code ?? 'workspace-file.external-app-unavailable';
        const next: ExternalAppsSnapshot = { ...this.snapshot, status: 'error', error: code };
        this.loadedAt = Date.now();
        this.publish(next);
        return next;
      } finally {
        this.inflight = null;
      }
    })();
    return this.inflight;
  }

  ordered(): ExternalAppEntryVm[] {
    return orderExternalApps(this.snapshot.entries, this.snapshot.preferences, this.snapshot.lastUsedAppId);
  }

  async openWith(appId: string, input: Omit<OpenWithExternalAppInput, 'appId'>): Promise<void> {
    await openWithExternalApp({ ...input, appId });
    this.publish({ ...this.snapshot, lastUsedAppId: appId });
    writeLastUsed(appId);
  }

  recordLastUsed(appId: string): void {
    if (this.snapshot.lastUsedAppId === appId) return;
    this.publish({ ...this.snapshot, lastUsedAppId: appId });
    writeLastUsed(appId);
  }

  /** After the settings page changes hidden/order/custom, re-detect (Rust invalidates its cache on save). */
  async refresh(): Promise<ExternalAppsSnapshot> {
    this.loadedAt = 0;
    return this.ensure(true);
  }

  resetForTests(): void {
    this.snapshot = { status: 'idle', entries: [], preferences: EMPTY_PREFERENCES, lastUsedAppId: null, error: null };
    this.inflight = null;
    this.loadedAt = 0;
    this.listeners.clear();
  }
}

export const externalAppsStore = new ExternalAppsStore();

export function useExternalApps(): ExternalAppsSnapshot {
  return useSyncExternalStore(externalAppsStore.subscribe, externalAppsStore.getSnapshot, externalAppsStore.getSnapshot);
}
