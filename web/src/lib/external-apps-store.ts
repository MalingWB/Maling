import { useSyncExternalStore } from 'react';
import { getExternalAppPreferences, listExternalApps, openWithExternalApp, saveExternalAppPreferences } from '@/api';
import { requestNavigation } from '@/lib/navigation-request';
import type { ExternalAppEntryVm, ExternalAppPreferencesVm, OpenWithExternalAppInput } from '@/types';

export const EXTERNAL_APPS_SETTINGS_SECTION_ID = 'settings-external-apps';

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
const PREFERENCES_NOT_READY = { code: 'workspace-file.external-app-invalid', params: { reason: 'preferences-not-ready' } } as const;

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

export function splitForSettings(entries: readonly ExternalAppEntryVm[], preferences: ExternalAppPreferencesVm) {
  const rank = new Map(preferences.order.map((id, index) => [id, index]));
  const detected = entries.filter((entry) => entry.available || !entry.builtin)
    .sort((a, b) => (rank.get(a.id) ?? preferences.order.length) - (rank.get(b.id) ?? preferences.order.length));
  return { detected, undetected: entries.filter((entry) => !entry.available && entry.builtin) };
}

export type ExternalAppEdit =
  | { kind: 'add'; path: string; label: string }
  | { kind: 'remove'; id: string }
  | { kind: 'visibility'; id: string; hidden: boolean }
  | { kind: 'move'; id: string; direction: -1 | 1 };

function applyEdit({ preferences, entries }: ExternalAppsSnapshot, edit: ExternalAppEdit): ExternalAppPreferencesVm | null {
  switch (edit.kind) {
    case 'add':
      return { ...preferences, custom: [...preferences.custom, { id: '', label: edit.label, executable: edit.path, argumentTemplate: '{file}' }] };
    case 'remove':
      if (!preferences.custom.some((app) => app.id === edit.id)) return null;
      return {
        custom: preferences.custom.filter((app) => app.id !== edit.id),
        hidden: preferences.hidden.filter((id) => id !== edit.id),
        order: preferences.order.filter((id) => id !== edit.id),
      };
    case 'visibility':
      if (!entries.some((app) => app.id === edit.id) || preferences.hidden.includes(edit.id) === edit.hidden) return null;
      return { ...preferences, hidden: edit.hidden ? [...preferences.hidden, edit.id] : preferences.hidden.filter((id) => id !== edit.id) };
    case 'move': {
      const ids = splitForSettings(entries, preferences).detected.map((entry) => entry.id);
      const index = ids.indexOf(edit.id);
      const target = index + edit.direction;
      if (index < 0 || target < 0 || target >= ids.length) return null;
      [ids[index], ids[target]] = [ids[target], ids[index]];
      // Change only the visible sequence; keep unavailable apps in their saved slots.
      const visible = new Set(ids);
      let i = 0;
      const order = preferences.order.map((id) => visible.has(id) ? ids[i++] : id);
      return { ...preferences, order: order.concat(ids.slice(i)) };
    }
  }
}

class ExternalAppsStore {
  private snapshot: ExternalAppsSnapshot = {
    status: 'idle', entries: [], preferences: EMPTY_PREFERENCES, lastUsedAppId: readLastUsed(), error: null,
  };
  private listeners = new Set<Listener>();
  private inflight: { settled: Promise<ExternalAppsSnapshot>; forcedRead: boolean } | null = null;
  private loadedAt = 0;
  private hasLoaded = false;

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

  /** Reads and whole-document writes share one sequence. A failed write rejects only its caller. */
  private sequence(operation: () => Promise<ExternalAppsSnapshot>, forcedRead = false): Promise<ExternalAppsSnapshot> {
    const result = (this.inflight?.settled ?? Promise.resolve()).then(operation);
    const flight = { settled: result.catch(() => this.snapshot), forcedRead };
    this.inflight = flight;
    void flight.settled.then(() => { if (this.inflight === flight) this.inflight = null; });
    return result;
  }

  ensure(force = false): Promise<ExternalAppsSnapshot> {
    if (this.inflight && (!force || this.inflight.forcedRead)) return this.inflight.settled;
    if (!force && this.loadedAt > 0 && Date.now() - this.loadedAt < ENTRIES_TTL_MS) return Promise.resolve(this.snapshot);
    return this.sequence(() => this.load(force), force);
  }

  private async load(force: boolean, saved?: ExternalAppPreferencesVm): Promise<ExternalAppsSnapshot> {
    if (this.snapshot.status !== 'loading') this.publish({ ...this.snapshot, status: 'loading', error: null });
    try {
      const [entries, preferences] = await Promise.all([listExternalApps(force), saved ?? getExternalAppPreferences()]);
      this.hasLoaded = true;
      this.publish({ ...this.snapshot, status: 'ready', entries, preferences, error: null });
    } catch (error) {
      const code = (error as { code?: string } | null)?.code ?? 'workspace-file.external-app-unavailable';
      this.publish({ ...this.snapshot, status: 'error', preferences: saved ?? this.snapshot.preferences, error: code });
    }
    this.loadedAt = Date.now();
    return this.snapshot;
  }

  async edit(change: ExternalAppEdit): Promise<ExternalAppsSnapshot> {
    if (!this.hasLoaded || this.snapshot.status === 'error') throw PREFERENCES_NOT_READY;
    return this.sequence(async () => {
      if (this.snapshot.status !== 'ready') throw PREFERENCES_NOT_READY;
      const next = applyEdit(this.snapshot, change);
      if (!next) return this.snapshot;
      this.publish({ ...this.snapshot, status: 'loading', error: null });
      let saved: ExternalAppPreferencesVm;
      try {
        saved = await saveExternalAppPreferences(next);
      } catch (error) {
        this.publish({ ...this.snapshot, status: 'ready' });
        throw error;
      }
      return this.load(true, saved);
    });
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

  refresh(): Promise<ExternalAppsSnapshot> {
    return this.ensure(true);
  }

  resetForTests(): void {
    this.snapshot = { status: 'idle', entries: [], preferences: EMPTY_PREFERENCES, lastUsedAppId: null, error: null };
    this.inflight = null;
    this.loadedAt = 0;
    this.hasLoaded = false;
    this.listeners.clear();
  }
}

export const externalAppsStore = new ExternalAppsStore();

export function useExternalApps(): ExternalAppsSnapshot {
  return useSyncExternalStore(externalAppsStore.subscribe, externalAppsStore.getSnapshot, externalAppsStore.getSnapshot);
}
