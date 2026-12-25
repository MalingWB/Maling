import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, Eye, Loader2, MessageSquare, Pencil } from 'lucide-react';
import { listLocalPendingSubmissions, recordLocalManualCheck } from '@/api';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Textarea } from '@/components/ui/textarea';
import { displayAppError } from '@/i18n';
import type {
  LocalPendingCategory, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery, RemoteBoardTaskVm,
  RemoteDeliveryOutcomeVm, RemoteQueueLocator, RemoteTaskGroupVm, RemoteTaskVm,
} from '@/types';
import { RemoteDeliverySheet, SubmissionStatus } from './RemoteDeliverySheet';
import { readFailure, type AccessLost } from './remoteTaskReads';

const CATEGORIES: readonly LocalPendingCategory[] = ['verify', 'revise'];
const DEFAULT_CATEGORY: LocalPendingCategory = 'verify';
const MAX_PAGE_ITEMS = 50;
const MAX_NOTE_BYTES = 4096;
const FRESH_TOKENS: Record<LocalPendingCategory, number> = { verify: 0, revise: 0 };

type FailureKind = 'error' | 'unavailable';
type LoadStatus = 'not-loaded' | 'loading' | 'ready' | 'error' | 'unavailable';

interface CategoryPage {
  status: LoadStatus;
  items: LocalPendingItemVm[];
  nextCursor: string | null;
  runtimeId: string | null;
  registrationId: string | null;
  loadingMore: boolean;
  moreError: FailureKind | null;
  refreshError: FailureKind | null;
  refreshing: boolean;
}

type SubmissionItem = Extract<LocalPendingItemVm, { kind: 'submission' }>;
interface TaskIdentity {
  group: RemoteTaskGroupVm;
  task: RemoteBoardTaskVm;
}
type SheetStage = 'review' | 'edit';
/** The open sheet stays on the page instance that listed its row. */
interface SheetTarget {
  locator: RemoteQueueLocator;
  revision: number;
  stage: SheetStage;
  identity?: TaskIdentity;
}
/** A draft saved from this list and not submitted yet; it stays reachable from the section header. */
interface SavedDraft {
  locator: RemoteQueueLocator;
  revision: number;
  identity?: TaskIdentity;
}

export interface RemotePendingSubmissionsProps {
  workspaceId: string;
  bindingGeneration: number;
  registrationId?: string;
  refreshToken?: number;
  groups: RemoteTaskGroupVm[];
  runs?: ReadonlyMap<string, RemoteTaskVm>;
  onSelectRun?: (projectId: string, taskId: string, runId: string) => void;
  onAccessLost: AccessLost;
}

function initialCategoryPage(): CategoryPage {
  return {
    status: 'not-loaded',
    items: [],
    nextCursor: null,
    runtimeId: null,
    registrationId: null,
    loadingMore: false,
    moreError: null,
    refreshError: null,
    refreshing: false,
  };
}

function initialPages(): Record<LocalPendingCategory, CategoryPage> {
  return { verify: initialCategoryPage(), revise: initialCategoryPage() };
}

/** A first page replaces whatever the tab held, including a failed load-more or refresh. */
function readyPage(page: LocalPendingPageVm): CategoryPage {
  return {
    status: 'ready',
    items: page.items,
    nextCursor: page.nextCursor,
    runtimeId: page.runtimeId,
    registrationId: page.registrationId,
    loadingMore: false,
    moreError: null,
    refreshError: null,
    refreshing: false,
  };
}

function mergePendingItems(previous: LocalPendingItemVm[], next: LocalPendingItemVm[]) {
  const merged = new Map(previous.map(item => [item.remoteTaskId, item]));
  for (const item of next) merged.set(item.remoteTaskId, item);
  return [...merged.values()];
}

function validatePendingPage(page: LocalPendingPageVm, expected: {
  workspaceId: string;
  bindingGeneration: number;
  category: LocalPendingCategory;
  cursor: string | null;
  registrationId?: string;
  previousRegistrationId: string | null;
  previousRuntimeId?: string | null;
}) {
  if (!page || typeof page !== 'object') throw new Error('Invalid local pending page');
  if (page.workspaceId !== expected.workspaceId || page.bindingGeneration !== expected.bindingGeneration
    || page.category !== expected.category) {
    throw new Error('Invalid local pending page');
  }
  if (!Array.isArray(page.items) || page.items.length > MAX_PAGE_ITEMS) {
    throw new Error('Invalid local pending page');
  }
  if (typeof page.runtimeId !== 'string' || !page.runtimeId.trim()
    || typeof page.registrationId !== 'string' || !page.registrationId.trim()
    || (page.nextCursor !== null && typeof page.nextCursor !== 'string')) {
    throw new Error('Invalid local pending page');
  }
  // A page of another registration or runtime cannot continue the one on screen.
  if (expected.cursor === null) {
    if (expected.registrationId !== undefined && page.registrationId !== expected.registrationId) {
      throw { code: 'multica.runtime-offline' };
    }
  } else if (expected.previousRegistrationId !== null && page.registrationId !== expected.previousRegistrationId) {
    throw { code: 'multica.runtime-offline' };
  }
  if (expected.previousRuntimeId !== undefined && expected.previousRuntimeId !== null
    && page.runtimeId !== expected.previousRuntimeId) {
    throw { code: 'multica.runtime-offline' };
  }
}

function pendingQuery(workspaceId: string, bindingGeneration: number, category: LocalPendingCategory,
  cursor: string | null, registrationId?: string): LocalPendingQuery {
  return {
    workspaceId,
    bindingGeneration,
    category,
    cursor,
    ...(registrationId !== undefined && { registrationId }),
  };
}

// Re-renders only when its own inputs change. A board refresh that reports the
 // same groups and runs keeps both prop objects and skips this whole section.
export const RemotePendingSubmissions = memo(function RemotePendingSubmissions({ workspaceId, bindingGeneration, registrationId, refreshToken, groups, runs, onSelectRun, onAccessLost }: RemotePendingSubmissionsProps) {
  const { t } = useTranslation();
  const [active, setActive] = useState<LocalPendingCategory>(DEFAULT_CATEGORY);
  const activeRef = useRef(active);
  activeRef.current = active;
  const [pages, setPages] = useState(initialPages);
  const pagesRef = useRef(pages);
  pagesRef.current = pages;
  const [manualCheck, setManualCheck] = useState<string | null>(null);
  const [sheet, setSheet] = useState<SheetTarget | null>(null);
  const [savedDrafts, setSavedDrafts] = useState<SavedDraft[]>([]);
  const onAccessLostRef = useRef(onAccessLost);
  useLayoutEffect(() => { onAccessLostRef.current = onAccessLost; });

  const tokensRef = useRef<Record<LocalPendingCategory, number>>({ ...FRESH_TOKENS });
  const generationRef = useRef(0);
  const mountedRef = useRef(true);
  const pendingRef = useRef(new Map<string, Promise<LocalPendingPageVm>>());
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      generationRef.current += 1;
    };
  }, []);

  const isCurrent = (category: LocalPendingCategory, token: number, generation: number) =>
    mountedRef.current && generation === generationRef.current && tokensRef.current[category] === token;

  // Late answers of the dropped pages no longer count.
  function retirePages() {
    generationRef.current += 1;
    pendingRef.current.clear();
  }
  // Drops every cached tab but one, which is left in the given status without rows.
  function onlyPage(category: LocalPendingCategory, status: LoadStatus) {
    retirePages();
    setPages(() => {
      const next = initialPages();
      next[category] = { ...initialCategoryPage(), status };
      return next;
    });
  }

  // Continuation pages must stay on the registration that produced the first page.
  function requestPage(category: LocalPendingCategory, cursor: string | null, previousRegistrationId: string | null) {
    const pinned = cursor === null ? registrationId : (previousRegistrationId ?? registrationId);
    const key = `${category}\u0000${cursor ?? ''}\u0000${pinned ?? ''}`;
    const existing = pendingRef.current.get(key);
    if (existing) return existing;
    const query = pendingQuery(workspaceId, bindingGeneration, category, cursor, pinned);
    let created: Promise<LocalPendingPageVm>;
    try {
      created = Promise.resolve(listLocalPendingSubmissions(query));
    } catch (error) {
      created = Promise.reject(error);
    }
    let tracked: Promise<LocalPendingPageVm>;
    tracked = created.finally(() => {
      if (pendingRef.current.get(key) === tracked) pendingRef.current.delete(key);
    });
    pendingRef.current.set(key, tracked);
    return tracked;
  }

  function fail(category: LocalPendingCategory, error: unknown, mode: 'first' | 'more') {
    let lost = false;
    const status = readFailure(error, reason => {
      lost = true;
      onAccessLostRef.current(reason);
    });
    if (lost) {
      onlyPage(category, status);
      return;
    }
    if (mode === 'first') {
      setPages(previous => ({ ...previous, [category]: { ...initialCategoryPage(), status } }));
      return;
    }
    setPages(previous => {
      const page = previous[category];
      return { ...previous, [category]: { ...page, loadingMore: false, moreError: status } };
    });
  }

  async function loadFirst(category: LocalPendingCategory) {
    const token = ++tokensRef.current[category];
    const generation = generationRef.current;
    setPages(previous => ({ ...previous, [category]: { ...initialCategoryPage(), status: 'loading' } }));
    try {
      const page = await requestPage(category, null, null);
      if (!isCurrent(category, token, generation)) return;
      validatePendingPage(page, {
        workspaceId, bindingGeneration, category, cursor: null, registrationId, previousRegistrationId: null,
        previousRuntimeId: null,
      });
      setPages(previous => ({ ...previous, [category]: readyPage(page) }));
    } catch (error) {
      if (!isCurrent(category, token, generation)) return;
      fail(category, error, 'first');
    }
  }

  // Post-write refresh keeps the active page visible, drops other cached tabs
  // and never falls back to a loading placeholder when rows are already shown.
  async function refreshActive() {
    const category = activeRef.current;
    const current = pagesRef.current[category];
    const token = ++tokensRef.current[category];
    for (const other of CATEGORIES) if (other !== category) tokensRef.current[other] += 1;
    const generation = generationRef.current;
    pendingRef.current.clear();
    const previousRuntimeId = current.status === 'ready' ? current.runtimeId : null;
    const readFirst = async () => {
      const page = await requestPage(category, null, null);
      if (!isCurrent(category, token, generation)) return;
      validatePendingPage(page, {
        workspaceId, bindingGeneration, category, cursor: null, registrationId, previousRegistrationId: null,
        previousRuntimeId,
      });
      setPages(previous => ({ ...previous, [category]: readyPage(page) }));
    };
    if (current.status !== 'ready') {
      setPages(previous => {
        const next = initialPages();
        next[category] = { ...initialCategoryPage(), status: 'loading' };
        return next;
      });
      try {
        await readFirst();
      } catch (error) {
        if (!isCurrent(category, token, generation)) return;
        fail(category, error, 'first');
      }
      return;
    }
    setPages(previous => {
      const next = initialPages();
      // Never revive a page snapshot from an older registration instance.
      next[category] = previous[category].status === 'ready'
        ? { ...previous[category], loadingMore: false, moreError: null, refreshError: null, refreshing: true }
        : { ...initialCategoryPage(), status: 'loading' };
      return next;
    });
    try {
      await readFirst();
    } catch (error) {
      if (!isCurrent(category, token, generation)) return;
      let lost = false;
      const status = readFailure(error, reason => {
        lost = true;
        onAccessLostRef.current(reason);
      });
      if (lost) {
        onlyPage(category, status);
        return;
      }
      setPages(previous => {
        const pageState = previous[category];
        if (pageState.status !== 'ready') {
          return { ...previous, [category]: { ...initialCategoryPage(), status } };
        }
        return { ...previous, [category]: { ...pageState, refreshError: status, refreshing: false } };
      });
    }
  }

  async function loadMore(category: LocalPendingCategory, cursor: string) {
    const state = pagesRef.current[category];
    if (state.status !== 'ready' || state.loadingMore || state.refreshing || state.nextCursor !== cursor) return;
    const token = ++tokensRef.current[category];
    const generation = generationRef.current;
    const previousRegistration = state.registrationId;
    setPages(previous => {
      const page = previous[category];
      if (page.status !== 'ready' || page.loadingMore || page.refreshing || page.nextCursor !== cursor) return previous;
      return { ...previous, [category]: { ...page, loadingMore: true, moreError: null } };
    });
    try {
      const page = await requestPage(category, cursor, previousRegistration);
      if (!isCurrent(category, token, generation)) return;
      validatePendingPage(page, {
        workspaceId, bindingGeneration, category, cursor, registrationId, previousRegistrationId: previousRegistration,
        previousRuntimeId: state.runtimeId,
      });
      setPages(previous => {
        const base = previous[category];
        if (base.status !== 'ready') return previous;
        return {
          ...previous,
          [category]: {
            ...base,
            items: mergePendingItems(base.items, page.items),
            nextCursor: page.nextCursor,
            loadingMore: false,
            moreError: null,
          },
        };
      });
    } catch (error) {
      if (!isCurrent(category, token, generation)) return;
      fail(category, error, 'more');
    }
  }

  // The registration instance is the identity of every cached page and of what was opened from it.
  function resetAndReload() {
    setSheet(null);
    setManualCheck(null);
    setSavedDrafts([]);
    tokensRef.current = { ...FRESH_TOKENS };
    onlyPage(activeRef.current, 'not-loaded');
    void loadFirst(activeRef.current);
  }

  useEffect(() => {
    // First paint is independent of the board page. The first arrival of a
    // registration id does not reload; only a replacement instance resets.
    void loadFirst(DEFAULT_CATEGORY);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const lastRegistrationId = useRef(registrationId);
  useEffect(() => {
    // A temporary unavailable board prop is not a new instance. Remember the last
    // real id so R1 -> undefined -> R2 still resets while R1 -> undefined -> R1 does not.
    if (registrationId === undefined) {
      setManualCheck(null);
      return;
    }
    const previous = lastRegistrationId.current;
    lastRegistrationId.current = registrationId;
    if (previous !== undefined && previous !== registrationId) resetAndReload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [registrationId]);

  const lastRefreshToken = useRef(refreshToken);
  useEffect(() => {
    if (lastRefreshToken.current === refreshToken) return;
    lastRefreshToken.current = refreshToken;
    // A new task start/refresh must not discard a saved draft that is still waiting for its submission.
    void refreshActive();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshToken]);

  const selectCategory = (value: string) => {
    const category = CATEGORIES.find(item => item === value);
    if (!category) return;
    // The inline editor belongs to a row of the tab being left.
    setManualCheck(null);
    setActive(category);
    if (pagesRef.current[category].status === 'not-loaded') void loadFirst(category);
  };

  const taskIndex = useMemo(() => {
    const index = new Map<string, TaskIdentity>();
    for (const group of groups) {
      for (const task of group.tasks) {
        if (task.remoteTaskId && !index.has(task.remoteTaskId)) index.set(task.remoteTaskId, { group, task });
      }
    }
    return index;
  }, [groups]);

  const page = pages[active];
  // Rows act on the page instance that listed them.
  const locatorFor = ({ remoteTaskId }: { remoteTaskId: string }): RemoteQueueLocator | null => {
    const current = pagesRef.current[activeRef.current];
    if (current.status !== 'ready' || current.runtimeId === null || current.registrationId === null) return null;
    return {
      workspaceId, bindingGeneration, runtimeId: current.runtimeId, registrationId: current.registrationId, remoteTaskId,
    };
  };
  const openSheet = (item: SubmissionItem, stage: SheetStage, identity?: TaskIdentity) => {
    const locator = locatorFor(item);
    if (locator) setSheet({ locator, revision: item.revision, stage, identity });
  };
  const dropSaved = (remoteTaskId: string) => setSavedDrafts(previous =>
    previous.filter(item => item.locator.remoteTaskId !== remoteTaskId));
  const toggleManualCheck = (remoteTaskId: string) =>
    setManualCheck(current => current === remoteTaskId ? null : remoteTaskId);
  // A recorded manual check already hides the row on the desktop side: drop it here, no reread.
  const handleRow = (category: LocalPendingCategory, remoteTaskId: string) => {
    setManualCheck(null);
    setPages(previous => {
      const target = previous[category];
      return { ...previous, [category]: { ...target, items: target.items.filter(item => item.remoteTaskId !== remoteTaskId) } };
    });
  };
  return <>
    <section data-testid="local-pending" className="min-w-0 border-b border-border/60 py-3">
      <h2 className="mb-2 text-xs font-medium text-muted-foreground">{t('remote.pending.title')}</h2>
      {savedDrafts.length > 0 && <div className="mb-2 flex flex-wrap gap-2">
        {savedDrafts.map((saved, index) => (
          <Button key={JSON.stringify([saved.locator, saved.revision])} type="button" variant="outline" size="sm"
            data-testid={index === 0 ? 'local-pending-saved-review' : `local-pending-saved-review-${saved.locator.remoteTaskId}`}
            onClick={() => setSheet({ locator: saved.locator, revision: saved.revision, stage: 'review', identity: saved.identity })}>
            {t('remote.result.reviewAction')}
          </Button>
        ))}
      </div>}
      <Tabs value={active} onValueChange={selectCategory} className="min-w-0 gap-2">
        <TabsList variant="line" className="max-w-full flex-wrap group-data-[orientation=horizontal]/tabs:h-auto">
          {CATEGORIES.map(category => <TabsTrigger key={category} value={category} data-testid={`local-pending-tab-${category}`}>
            {t(`remote.pending.tab.${category}`)}
          </TabsTrigger>)}
        </TabsList>
        <TabsContent value={active} className="min-w-0 outline-none">
          <PendingPageView page={page} category={active} taskIndex={taskIndex} runs={runs} onSelectRun={onSelectRun}
            manualCheck={manualCheck} locatorFor={locatorFor} accessLost={reason => onAccessLostRef.current(reason)}
            onOpen={openSheet} onToggleCheck={toggleManualCheck} onHandled={handleRow}
            onRetryFirst={() => void loadFirst(active)} onRefresh={() => void refreshActive()}
            onMore={cursor => void loadMore(active, cursor)} />
        </TabsContent>
      </Tabs>
    </section>
    {sheet && <RemoteDeliverySheet
      key={JSON.stringify([sheet.locator, sheet.revision, sheet.stage])}
      locator={sheet.locator}
      revision={sheet.revision}
      stage={sheet.stage}
      identity={sheet.identity}
      onClose={() => {
        setSheet(null);
        void refreshActive();
      }}
      onStale={resetAndReload}
      onSaved={delivery => setSavedDrafts(previous => [
        ...previous.filter(item => item.locator.remoteTaskId !== sheet.locator.remoteTaskId),
        { locator: sheet.locator, revision: delivery.revision, identity: sheet.identity },
      ])}
      // A submit that only failed its checks leaves the draft unsubmitted, so its way back stays.
      onSubmitted={delivery => { if (delivery.submission.state !== 'none') dropSaved(sheet.locator.remoteTaskId); }}
      onAccessLost={reason => onAccessLostRef.current(reason)}
    />}
  </>;
});

function PendingPageView({ page, category, taskIndex, runs, onSelectRun, manualCheck, locatorFor, accessLost, onOpen,
  onToggleCheck, onHandled, onRetryFirst, onRefresh, onMore }: {
  page: CategoryPage;
  category: LocalPendingCategory;
  taskIndex: Map<string, TaskIdentity>;
  runs?: ReadonlyMap<string, RemoteTaskVm>;
  onSelectRun?: (projectId: string, taskId: string, runId: string) => void;
  manualCheck: string | null;
  locatorFor: (item: { remoteTaskId: string }) => RemoteQueueLocator | null;
  accessLost: AccessLost;
  onOpen: (item: SubmissionItem, stage: SheetStage, identity?: TaskIdentity) => void;
  onToggleCheck: (remoteTaskId: string) => void;
  onHandled: (category: LocalPendingCategory, remoteTaskId: string) => void;
  onRetryFirst: () => void;
  onRefresh: () => void;
  onMore: (cursor: string) => void;
}) {
  const { t } = useTranslation();
  if (page.status === 'not-loaded' || page.status === 'loading') {
    return <p role="status" className="flex items-center justify-center gap-2 py-6 text-sm text-muted-foreground">
      <Loader2 className="size-4 animate-spin" />{t('remote.pending.loading')}
    </p>;
  }
  if (page.status === 'unavailable') {
    return <div className="flex flex-wrap items-center justify-center gap-2 py-5 text-sm">
      <p role="alert" className="text-muted-foreground">{t('remote.pending.unavailable')}</p>
      <Button size="sm" variant="outline" data-testid="local-pending-retry" onClick={onRetryFirst}>{t('common.retry')}</Button>
    </div>;
  }
  if (page.status === 'error') {
    return <div className="flex flex-wrap items-center justify-center gap-2 py-5 text-sm">
      <p role="alert" className="text-destructive">{t('remote.pending.loadFailed')}</p>
      <Button size="sm" variant="outline" data-testid="local-pending-retry" onClick={onRetryFirst}>{t('common.retry')}</Button>
    </div>;
  }
  return <div className="min-w-0">
    {page.refreshError && <div className="flex flex-wrap items-center justify-center gap-2 py-2 text-sm">
      <p role="alert" className={page.refreshError === 'unavailable' ? 'text-muted-foreground' : 'text-destructive'}>
        {t(page.refreshError === 'unavailable' ? 'remote.pending.unavailable' : 'remote.pending.loadFailed')}
      </p>
      <Button size="sm" variant="outline" data-testid="local-pending-refresh-retry" onClick={onRefresh}>{t('common.retry')}</Button>
    </div>}
    {page.items.length > 0 && <ul className="divide-y divide-border/60">
      {page.items.map(item => <PendingItem key={item.remoteTaskId} item={item} category={category}
        identity={taskIndex.get(item.remoteTaskId)} runs={runs} onSelectRun={onSelectRun}
        manualCheck={manualCheck && item.remoteTaskId === manualCheck ? locatorFor(item) : null}
        refreshing={page.refreshing} onOpen={onOpen} onToggleCheck={onToggleCheck}
        onHandled={onHandled} accessLost={accessLost} />)}
    </ul>}
    {page.items.length === 0 && !page.nextCursor && !page.moreError && !page.refreshError && <p role="status"
      className="py-6 text-center text-sm text-muted-foreground">{t('remote.pending.empty')}</p>}
    {page.moreError && <div className="flex flex-wrap items-center justify-center gap-2 py-3 text-sm">
      {page.moreError === 'unavailable'
        ? <p role="alert" className="text-muted-foreground">{t('remote.pending.unavailable')}</p>
        : <>
          <p role="alert" className="text-destructive">{t('remote.pending.loadFailed')}</p>
          {page.nextCursor && <Button size="sm" variant="outline" data-testid="local-pending-retry"
            onClick={() => onMore(page.nextCursor!)}>{t('common.retry')}</Button>}
        </>}
    </div>}
    {!page.moreError && page.nextCursor && <div className="flex justify-center pt-2">
      <Button variant="outline" size="sm" disabled={page.loadingMore || page.refreshing} data-testid="local-pending-more"
        onClick={() => onMore(page.nextCursor!)}>
        {page.loadingMore || page.refreshing ? <Loader2 className="animate-spin" /> : <ChevronDown />}{t('remote.pending.more')}
      </Button>
    </div>}
  </div>;
}

function PendingItem({ item, category, identity, runs, onSelectRun, manualCheck, refreshing, onOpen, onToggleCheck,
  onHandled, accessLost }: {
  item: LocalPendingItemVm;
  category: LocalPendingCategory;
  identity?: TaskIdentity;
  runs?: ReadonlyMap<string, RemoteTaskVm>;
  onSelectRun?: (projectId: string, taskId: string, runId: string) => void;
  /** The locator of the row whose inline manual check is open. */
  manualCheck: RemoteQueueLocator | null;
  refreshing: boolean;
  onOpen: (item: SubmissionItem, stage: SheetStage, identity?: TaskIdentity) => void;
  onToggleCheck: (remoteTaskId: string) => void;
  onHandled: (category: LocalPendingCategory, remoteTaskId: string) => void;
  accessLost: AccessLost;
}) {
  const { t } = useTranslation();
  const { remoteTaskId } = item;
  if (item.kind === 'corrupt') {
    return <li data-testid={`local-pending-item-${remoteTaskId}`}
      className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1.5 py-2">
      <PendingTaskLabel remoteTaskId={remoteTaskId} identity={identity} />
      <span className="text-xs text-muted-foreground">{t('remote.pending.corrupt')}</span>
    </li>;
  }
  const run = runs?.get(remoteTaskId);
  const runTarget = run?.projectId?.trim() && run.localTaskId?.trim() && run.runId?.trim() ? run : undefined;
  return <li data-testid={`local-pending-item-${remoteTaskId}`} className="min-w-0 py-2">
    <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1.5">
      <PendingTaskLabel remoteTaskId={remoteTaskId} identity={identity} />
      <SubmissionStatus submission={item} />
      <span className="text-xs tabular-nums text-muted-foreground">{t('remote.pending.revision', { revision: item.revision })}</span>
      <div className="flex shrink-0 flex-wrap items-center gap-x-2 gap-y-1">
        {/* Only a failed row has a draft to change; an unknown one is resubmitted from the sheet. */}
        {item.state === 'failed' && <Button type="button" variant="outline" size="sm"
          data-testid={`local-pending-edit-${remoteTaskId}`} disabled={refreshing}
          onClick={() => onOpen(item, 'edit', identity)}>
          <Pencil />{t('remote.delivery.edit')}
        </Button>}
        <Button type="button" variant="outline" size="sm"
          data-testid={`local-pending-manual-check-${remoteTaskId}`} disabled={refreshing}
          aria-expanded={manualCheck !== null} onClick={() => onToggleCheck(remoteTaskId)}>
          <Check />{t('remote.pending.manualCheckAction')}
        </Button>
        {runTarget && onSelectRun && <Button type="button" variant="ghost" size="sm"
          data-testid={`local-pending-open-${remoteTaskId}`}
          onClick={() => onSelectRun(runTarget.projectId!, runTarget.localTaskId!, runTarget.runId!)}>
          <MessageSquare />{t('remote.board.openRun')}
        </Button>}
        <Button type="button" variant="ghost" size="sm"
          data-testid={`local-pending-view-${remoteTaskId}`} onClick={() => onOpen(item, 'review', identity)}>
          <Eye />{t('remote.pending.view')}
        </Button>
      </div>
    </div>
    {manualCheck && <ManualCheckEditor locator={manualCheck} revision={item.revision} accessLost={accessLost}
      onCancel={() => onToggleCheck(remoteTaskId)} onRecorded={() => onHandled(category, remoteTaskId)} />}
  </li>;
}

function PendingTaskLabel({ remoteTaskId, identity }: { remoteTaskId: string; identity?: TaskIdentity }) {
  const { t } = useTranslation();
  if (!identity) return <p className="min-w-0 flex-[1_1_14rem] break-all">{remoteTaskId}</p>;
  const { group, task } = identity;
  return <div className="min-w-0 flex-[1_1_14rem] space-y-0.5">
    <p className="min-w-0 break-words">
      {group.issueKey && <span className="mr-2 break-all text-xs font-medium text-muted-foreground">{group.issueKey}</span>}
      {group.issueTitle || remoteTaskId}
    </p>
    <p className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs text-muted-foreground">
      <span className="min-w-0 break-words">{task.nodeName}</span>
      {task.round > 0 && <span className="shrink-0 tabular-nums">{t('remote.queue.round', { round: task.round })}</span>}
      {task.agentName && <span className="min-w-0 break-words">{task.agentName}</span>}
    </p>
  </div>;
}

/** The manual note of one row; it owns its text, progress and failure. */
function ManualCheckEditor({ locator, revision, accessLost, onRecorded, onCancel }: {
  locator: RemoteQueueLocator;
  revision: number;
  accessLost: AccessLost;
  onRecorded: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const [note, setNote] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const mountedRef = useRef(true);
  const submittingRef = useRef(false);
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; };
  }, []);
  const trimmed = note.trim();
  const tooLong = new TextEncoder().encode(trimmed).length > MAX_NOTE_BYTES;
  const cancel = () => { if (!submittingRef.current) onCancel(); };
  async function submit() {
    if (!trimmed || tooLong || submittingRef.current) return;
    submittingRef.current = true;
    setSubmitting(true);
    setError(null);
    try {
      await recordLocalManualCheck({ locator, revision, note: trimmed });
      if (!mountedRef.current) return;
      onRecorded();
    } catch (failure) {
      if (!mountedRef.current) return;
      readFailure(failure, accessLost);
      if (!mountedRef.current) return;
      submittingRef.current = false;
      setSubmitting(false);
      setError(failure);
    }
  }
  const testId = (part: string) => `local-pending-manual-${part}-${locator.remoteTaskId}`;
  return <div className="mb-2 ml-4 space-y-2 border-l-2 border-border/60 py-2 pl-4">
    <Label htmlFor={testId('note')}>{t('remote.pending.manualLabel')}</Label>
    <Textarea id={testId('note')} data-testid={testId('note')} value={note} rows={5} disabled={submitting}
      placeholder={t('remote.pending.manualPlaceholder')} className="min-h-24 resize-y [overflow-wrap:anywhere]"
      onChange={event => setNote(event.target.value)} />
    <p className="text-xs text-muted-foreground">{t('remote.pending.manualHint')}</p>
    {tooLong && <p role="alert" data-testid={`local-pending-manual-limit-${locator.remoteTaskId}`} className="text-xs text-destructive">
      {t('remote.pending.manualTooLong')}
    </p>}
    {error !== null && <p role="alert" data-testid={testId('error')}
      className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
      {displayAppError(t, error)}
    </p>}
    <div className="flex flex-wrap items-center gap-2">
      <Button type="button" variant="outline" size="sm" data-testid={testId('cancel')} disabled={submitting} onClick={cancel}>
        {t('common.cancel')}
      </Button>
      <Button type="button" size="sm" data-testid={testId('submit')} disabled={!trimmed || tooLong || submitting}
        onClick={() => void submit()}>
        {submitting && <Loader2 className="animate-spin" />}
        {submitting ? t('remote.pending.manualRecording') : t('common.confirm')}
      </Button>
    </div>
  </div>;
}
