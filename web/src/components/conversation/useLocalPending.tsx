import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { listLocalPendingSubmissions } from '@/api';
import { useStableCallbacks } from '@/hooks/use-stable-callbacks';
import { RefreshSingleFlight } from '@/lib/refresh-single-flight';
import type {
  LocalPendingCategory, LocalPendingItemVm, RemoteDeliveryOutcomeVm, RemoteQueueLocator,
} from '@/types';
import { checkBoardScope, readFailure, runScopedRead, type AccessLost, type BoardScope } from './remoteTaskReads';

export const CATEGORIES: readonly LocalPendingCategory[] = ['draft', 'revise', 'verify'];
const PAGE_LIMIT = 50;
const WINDOW_PAGES = 3;
const STATES = { draft: 'none', revise: 'failed', verify: 'unknown' } as const;
export type Registration = Omit<RemoteQueueLocator, 'remoteTaskId'>;
// A first read may discover a registration only when B1 had a transport failure. Once
// any read has established it all pages and all subsequent writes pin this same identity.
export interface PendingScope extends BoardScope {
  registration: Registration | null;
  accept(registration: Registration): void;
}
export interface PendingEntry { category: LocalPendingCategory; item: LocalPendingItemVm }
interface Chunk {
  registration: Registration;
  cursor: string | null;
  nextCursor: string | null;
  entries: PendingEntry[];
}
type Operation = 'first' | 'more' | 'refresh';
interface Window {
  scope: PendingScope | null;
  chunks: Chunk[];
  reading?: Operation;
  failure?: { operation: Operation; status: 'unavailable' | 'error' };
  clipped?: boolean;
}

function newer(a: LocalPendingItemVm, b: LocalPendingItemVm) {
  if (a.kind === 'submission' && b.kind === 'submission' && a.revision !== b.revision) return a.revision > b.revision;
  return a.updatedAt > b.updatedAt;
}

function sameItem(a: LocalPendingItemVm, b: LocalPendingItemVm) {
  if (a.remoteTaskId !== b.remoteTaskId || a.updatedAt !== b.updatedAt || a.kind !== b.kind) return false;
  if (a.kind === 'corrupt' || b.kind === 'corrupt') return true;
  return a.state === b.state && a.revision === b.revision && a.resubmittable === b.resubmittable && a.missingResult === b.missingResult
    && a.step === b.step && a.field === b.field && a.ordinal === b.ordinal
    && Object.keys(a.detail ?? {}).length === Object.keys(b.detail ?? {}).length
    && Object.entries(a.detail ?? {}).every(([key, value]) => b.detail?.[key] === value);
}

async function readChunk(scope: PendingScope, category: LocalPendingCategory, cursor: string | null,
  previous?: Chunk): Promise<Chunk> {
  const { workspaceId, bindingGeneration, registration } = scope;
  const page = await listLocalPendingSubmissions({ workspaceId, bindingGeneration, category, cursor,
    ...(registration && { registrationId: registration.registrationId }) });
  checkBoardScope(scope, page);
  if (!page.registrationId?.trim() || !page.runtimeId?.trim() || page.category !== category
    || !Array.isArray(page.items) || page.items.length > PAGE_LIMIT
    || (page.nextCursor !== null && (typeof page.nextCursor !== 'string' || !page.nextCursor.trim() || page.nextCursor === cursor))) {
    throw new Error('Invalid local pending page');
  }
  const prior = new Map(previous?.entries.map(entry => [entry.item.remoteTaskId, entry]));
  const entries = page.items.map(item => {
    if (!item.remoteTaskId?.trim() || (item.kind !== 'corrupt' && (item.kind !== 'submission'
      || item.state !== STATES[category] || !Number.isSafeInteger(item.revision) || item.revision < 1))) {
      throw new Error('Invalid local pending item');
    }
    const old = prior.get(item.remoteTaskId);
    return old && (sameItem(old.item, item) || newer(old.item, item)) ? old : { item, category };
  });
  if (registration && (registration.registrationId !== page.registrationId || registration.runtimeId !== page.runtimeId)) {
    throw { code: 'multica.runtime-offline' };
  }
  return { cursor, nextCursor: page.nextCursor, entries,
    registration: registration ?? { workspaceId, bindingGeneration, runtimeId: page.runtimeId, registrationId: page.registrationId } };
}

// Each category has its own cursor and failure boundary. Keep the first page plus the two most
// recent continuations. Refresh only these bounded cursors, never the user's whole history.
function useCategory(scope: PendingScope | null, category: LocalPendingCategory, onAccessLost: AccessLost) {
  const [view, setView] = useState<Window>({ scope: null, chunks: [] });
  const flights = useMemo(() => new RefreshSingleFlight(), [scope]);
  const latest = useRef(view);
  const sequence = useRef(0);
  const queued = useRef(false);
  const publish = (next: Window) => { latest.current = next; setView(next); };
  const { read, apply } = useStableCallbacks<{
    read(operation: Operation): Promise<void>;
    apply(entry: PendingEntry, replacement?: PendingEntry): void;
  }>({
    async read(operation: Operation): Promise<void> {
      if (!scope) return;
      const base: Window = latest.current.scope === scope ? latest.current : { scope, chunks: [] };
      const next = base.chunks.at(-1)?.nextCursor;
      if (operation === 'more' && (base.reading || !next)) return;
      if (operation === 'refresh' && base.reading === 'more') { queued.current = true; return; }
      const token = ++sequence.current;
      const current = () => sequence.current === token;
      publish({ ...base, reading: operation, failure: undefined });
      const key = JSON.stringify([scope.workspaceId, scope.bindingGeneration, operation === 'more' ? next : null]);
      try {
        const chunks = await runScopedRead(flights, key, async () => {
          if (operation === 'more') return [...base.chunks, await readChunk(scope, category, next!)];
          if (operation === 'first' || !base.chunks.length) return [await readChunk(scope, category, null)];
          // A new item can shift the page boundary. Follow the refreshed cursor chain so that
          // the item pushed off the first page cannot disappear between two old cursors.
          const refreshed: Chunk[] = [];
          for (const page of base.chunks) {
            const cursor = refreshed.length === 1 && base.clipped ? page.cursor : refreshed.at(-1)?.nextCursor;
            if (cursor === null || !current()) break;
            refreshed.push(await readChunk(scope, category, cursor ?? null, page));
          }
          return refreshed;
        }, operation === 'refresh', current);
        if (!current()) return;
        if (chunks.length) scope.accept(chunks[0].registration);
        const clipped = chunks.length > WINDOW_PAGES || (operation !== 'first' && base.clipped);
        if (chunks.length > WINDOW_PAGES) chunks.splice(1, chunks.length - WINDOW_PAGES);
        publish({ scope, chunks, clipped });
      } catch (error) {
        if (!current()) return;
        let lost = false;
        const status = readFailure(error, reason => { lost = true; onAccessLost(reason); });
        if (lost) { queued.current = false; return; }
        publish({ ...base, reading: undefined, failure: { operation, status } });
      } finally {
        if (current() && queued.current) { queued.current = false; void read('refresh'); }
      }
    },
    // A write hands the board its new state. An outstanding read must not put the old row back.
    apply(entry: PendingEntry, replacement?: PendingEntry) {
      const base = latest.current;
      if (!scope?.registration || base.scope !== scope) return;
      const id = entry.item.remoteTaskId;
      const chunks = base.chunks.map(page => ({ ...page, entries: page.entries.filter(row => row.item.remoteTaskId !== id) }));
      if (replacement?.category === category) {
        if (!chunks.length) chunks.push({ registration: scope.registration, cursor: null, nextCursor: null, entries: [] });
        chunks[0].entries.unshift(replacement);
      }
      ++sequence.current;
      queued.current = false;
      const overflow = (chunks[0]?.entries.length ?? 0) > PAGE_LIMIT;
      if (overflow) chunks[0].entries.pop();
      publish({ ...base, chunks, reading: undefined });
      // Refresh moves the displaced boundary item to the next page.
      if (base.reading || overflow) void read('refresh');
    },
  });
  useLayoutEffect(() => () => { ++sequence.current; queued.current = false; }, [scope]);
  useEffect(() => { if (scope) void read('first'); }, [read, scope]);
  return { view: scope && view.scope === scope ? view : null, read, apply };
}

export function useLocalPending(scope: PendingScope | null, onAccessLost: AccessLost) {
  const draft = useCategory(scope, 'draft', onAccessLost);
  const revise = useCategory(scope, 'revise', onAccessLost);
  const verify = useCategory(scope, 'verify', onAccessLost);
  const pages = { draft, revise, verify };
  const byTask = useMemo(() => {
    const index = new Map<string, PendingEntry>();
    for (const view of [draft.view, revise.view, verify.view]) {
      for (const chunk of view?.chunks ?? []) for (const entry of chunk.entries) {
        const id = entry.item.remoteTaskId;
        const existing = index.get(id);
        if (!existing || newer(entry.item, existing.item)) index.set(id, entry);
      }
    }
    return index;
  }, [draft.view, revise.view, verify.view]);
  function settle(entry: PendingEntry, result?: RemoteDeliveryOutcomeVm) {
    const latest = byTask.get(entry.item.remoteTaskId)?.item;
    if (result && latest?.kind === 'submission' && latest.revision > result.revision) return;
    const category = CATEGORIES.find(name => STATES[name] === result?.submission.state);
    const replacement: PendingEntry | undefined = result && category ? {
      category, item: { kind: 'submission', remoteTaskId: entry.item.remoteTaskId, updatedAt: entry.item.updatedAt,
        revision: result.revision, resubmittable: result.resubmittable, ...result.submission, state: STATES[category], missingResult: result.missingResult },
    } : undefined;
    for (const name of CATEGORIES) pages[name].apply(entry, replacement);
  }
  return { pages, byTask, settle, refresh: () => { for (const name of CATEGORIES) void pages[name].read('refresh'); } };
}

export type LocalPendingApi = ReturnType<typeof useLocalPending>;
