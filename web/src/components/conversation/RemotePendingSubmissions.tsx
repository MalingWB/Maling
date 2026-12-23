import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, Eye, Loader2, MessageSquare, Pencil, Play } from 'lucide-react';
import { continueLocalPendingSubmission, listLocalPendingSubmissions } from '@/api';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { displayAppError } from '@/i18n';
import type {
  ContinueLocalSubmissionRequest, LocalPendingCategory, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery,
  RemoteQueueLocator, RemoteTaskGroupVm, RemoteTaskVm,
} from '@/types';
import { RemoteDeliveryReviewSheet } from './RemoteDeliveryReviewSheet';
import { RemoteDeliveryRevisionSheet } from './RemoteDeliveryRevisionSheet';
import { RemotePendingDraftSheet, type SubmissionItem, type TaskIdentity } from './RemotePendingDraftSheet';
import { RemotePendingManualCheckDialog } from './RemotePendingManualCheckDialog';
import { readFailure, type AccessLost } from './remoteTaskReads';

const CATEGORIES: readonly LocalPendingCategory[] = ['verify', 'revise', 'continue'];
const DEFAULT_CATEGORY: LocalPendingCategory = 'verify';
const MAX_PAGE_ITEMS = 50;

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

interface ViewingDraft {
  item: SubmissionItem;
  identity?: TaskIdentity;
  registrationId: string | null;
}

interface ContinueSubmissionTarget {
  category: LocalPendingCategory;
  runtimeId: string;
  registrationId: string;
  item: SubmissionItem;
}

interface ContinueFailure {
  category: LocalPendingCategory;
  error: unknown;
}

interface RevisionTarget {
  runtimeId: string;
  registrationId: string;
  item: SubmissionItem;
}

interface ManualCheckTarget {
  runtimeId: string;
  registrationId: string;
  item: SubmissionItem;
}

interface SavedRevision {
  locator: RemoteQueueLocator;
  revision: number;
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

function submissionContinueKey(category: LocalPendingCategory, item: SubmissionItem) {
  return JSON.stringify([category, item.remoteTaskId, item.operationId, item.revision, item.step,
    item.field ?? null, item.ordinal ?? null]);
}

function initialPages(): Record<LocalPendingCategory, CategoryPage> {
  return {
    verify: initialCategoryPage(),
    revise: initialCategoryPage(),
    continue: initialCategoryPage(),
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
  const [viewing, setViewing] = useState<ViewingDraft | null>(null);
  const [revisionTarget, setRevisionTarget] = useState<RevisionTarget | null>(null);
  const [manualCheckTarget, setManualCheckTarget] = useState<ManualCheckTarget | null>(null);
  const [savedRevisions, setSavedRevisions] = useState<SavedRevision[]>([]);
  const [reviewingSaved, setReviewingSaved] = useState<SavedRevision | null>(null);
  const reviewSettledRef = useRef(false);
  const [continueFailure, setContinueFailure] = useState<ContinueFailure | null>(null);
  const [continuingKey, setContinuingKey] = useState<string | null>(null);
  const continuingRef = useRef<string | null>(null);
  const continueTokenRef = useRef(0);
  const onAccessLostRef = useRef(onAccessLost);
  useLayoutEffect(() => { onAccessLostRef.current = onAccessLost; });

  const tokensRef = useRef<Record<LocalPendingCategory, number>>({ verify: 0, revise: 0, continue: 0 });
  const generationRef = useRef(0);
  const mountedRef = useRef(true);
  const pendingRef = useRef(new Map<string, Promise<LocalPendingPageVm>>());
  useLayoutEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      generationRef.current += 1;
      continueTokenRef.current += 1;
      continuingRef.current = null;
    };
  }, []);

  const isCurrent = (category: LocalPendingCategory, token: number, generation: number) =>
    mountedRef.current && generation === generationRef.current && tokensRef.current[category] === token;

  function resetContinueAction() {
    continueTokenRef.current += 1;
    continuingRef.current = null;
    setContinuingKey(null);
    setContinueFailure(null);
  }

  function clearCategoryFailure(category: LocalPendingCategory) {
    setContinueFailure(previous => previous?.category === category ? null : previous);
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
      generationRef.current += 1;
      pendingRef.current.clear();
      resetContinueAction();
      setPages(() => {
        const next = initialPages();
        next[category] = { ...initialCategoryPage(), status };
        return next;
      });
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
    clearCategoryFailure(category);
    setPages(previous => ({ ...previous, [category]: { ...initialCategoryPage(), status: 'loading' } }));
    try {
      const page = await requestPage(category, null, null);
      if (!isCurrent(category, token, generation)) return;
      validatePendingPage(page, {
        workspaceId, bindingGeneration, category, cursor: null, registrationId, previousRegistrationId: null,
        previousRuntimeId: null,
      });
      setPages(previous => ({
        ...previous,
        [category]: {
          status: 'ready',
          items: page.items,
          nextCursor: page.nextCursor,
          runtimeId: page.runtimeId,
          registrationId: page.registrationId,
          loadingMore: false,
          moreError: null,
          refreshError: null,
          refreshing: false,
        },
      }));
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
    clearCategoryFailure(category);
    const previousRuntimeId = current.status === 'ready' ? current.runtimeId : null;
    const readFirst = async () => {
      const page = await requestPage(category, null, null);
      if (!isCurrent(category, token, generation)) return;
      validatePendingPage(page, {
        workspaceId, bindingGeneration, category, cursor: null, registrationId, previousRegistrationId: null,
        previousRuntimeId,
      });
      setPages(previous => ({
        ...previous,
        [category]: {
          status: 'ready',
          items: page.items,
          nextCursor: page.nextCursor,
          runtimeId: page.runtimeId,
          registrationId: page.registrationId,
          loadingMore: false,
          moreError: null,
          refreshError: null,
          refreshing: false,
        },
      }));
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
        generationRef.current += 1;
        pendingRef.current.clear();
        setPages(() => {
          const next = initialPages();
          next[category] = { ...initialCategoryPage(), status };
          return next;
        });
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
    clearCategoryFailure(category);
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

  async function continueSubmission(target: ContinueSubmissionTarget) {
    const { category, runtimeId: targetRuntimeId, registrationId: targetRegistrationId, item } = target;
    if (continuingRef.current !== null) return;
    const current = pagesRef.current[category];
    if (current.status !== 'ready' || current.refreshing || current.runtimeId !== targetRuntimeId
      || current.registrationId !== targetRegistrationId) return;
    const key = submissionContinueKey(category, item);
    const token = ++continueTokenRef.current;
    const generation = generationRef.current;
    continuingRef.current = key;
    setContinuingKey(key);
    setContinueFailure(null);
    const request: ContinueLocalSubmissionRequest = {
      locator: {
        workspaceId,
        bindingGeneration,
        runtimeId: targetRuntimeId,
        registrationId: targetRegistrationId,
        remoteTaskId: item.remoteTaskId,
      },
      operationId: item.operationId,
      revision: item.revision,
      step: item.step,
      ...(item.field !== undefined ? { field: item.field } : {}),
      ...(item.ordinal !== undefined ? { ordinal: item.ordinal } : {}),
    };
    try {
      try {
        await continueLocalPendingSubmission(request);
      } catch (error) {
        if (!mountedRef.current || generation !== generationRef.current || continueTokenRef.current !== token) return;
        readFailure(error, reason => onAccessLostRef.current(reason));
        setContinueFailure({ category, error });
        return;
      }
      if (!mountedRef.current || generation !== generationRef.current || continueTokenRef.current !== token) return;
      setContinueFailure(null);
      continuingRef.current = null;
      setContinuingKey(null);
      if (activeRef.current !== category) {
        // The user moved to another tab while the continuation was in flight:
        // drop the initiating tab so it reloads on return; never refresh an
        // unrelated active tab or leave a stale row behind.
        tokensRef.current[category] += 1;
        pendingRef.current.clear();
        setPages(previous => ({ ...previous, [category]: initialCategoryPage() }));
        return;
      }
      await refreshActive();
    } finally {
      if (mountedRef.current && continueTokenRef.current === token) {
        continuingRef.current = null;
        setContinuingKey(null);
      }
    }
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
      setViewing(null);
      setManualCheckTarget(null);
      return;
    }
    const previous = lastRegistrationId.current;
    lastRegistrationId.current = registrationId;
    if (previous !== undefined && previous !== registrationId) {
      setViewing(null);
      setRevisionTarget(null);
      setManualCheckTarget(null);
      setSavedRevisions([]);
      setReviewingSaved(null);
      reviewSettledRef.current = false;
      resetContinueAction();
      generationRef.current += 1;
      pendingRef.current.clear();
      tokensRef.current = { verify: 0, revise: 0, continue: 0 };
      setPages(initialPages());
      void loadFirst(active);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [registrationId]);

  const lastRefreshToken = useRef(refreshToken);
  useEffect(() => {
    if (lastRefreshToken.current === refreshToken) return;
    lastRefreshToken.current = refreshToken;
    // A new task start/refresh must not discard a saved revision that is still
    // waiting for its review/submission.
    void refreshActive();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshToken]);

  const selectCategory = (value: string) => {
    const category = CATEGORIES.find(item => item === value);
    if (!category) return;
    // Clear only an error that was visible on the tab being left; a failure
    // recorded for another tab stays until that tab is opened or retried.
    setContinueFailure(previous => previous?.category === active ? null : previous);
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
  const openViewing = (item: SubmissionItem, identity?: TaskIdentity) => {
    setViewing({ item, identity, registrationId: page.registrationId });
  };
  const onDraftStale = () => {
    setViewing(null);
    setRevisionTarget(null);
    setManualCheckTarget(null);
    setSavedRevisions([]);
    setReviewingSaved(null);
    reviewSettledRef.current = false;
    resetContinueAction();
    generationRef.current += 1;
    pendingRef.current.clear();
    tokensRef.current = { verify: 0, revise: 0, continue: 0 };
    setPages(initialPages());
    void loadFirst(activeRef.current);
  };
  const openRevision = (target: RevisionTarget) => {
    setRevisionTarget(target);
  };
  const openManualCheck = (target: ManualCheckTarget) => {
    setManualCheckTarget(target);
  };
  return <>
    <section data-testid="local-pending" className="min-w-0 border-b border-border/60 py-3">
      <h2 className="mb-2 text-xs font-medium text-muted-foreground">{t('remote.pending.title')}</h2>
      {savedRevisions.length > 0 && !reviewingSaved && <div className="mb-2 flex flex-wrap gap-2">
        {savedRevisions.map((saved, index) => <Button key={JSON.stringify([saved.locator, saved.revision])}
          type="button" variant="outline" size="sm"
          data-testid={index === 0 ? 'local-pending-revision-review' : `local-pending-revision-review-${saved.locator.remoteTaskId}`}
          onClick={() => {
            reviewSettledRef.current = false;
            setReviewingSaved(saved);
          }}>
          {t('remote.revision.pendingReviewAction')}
        </Button>)}
      </div>}
      <Tabs value={active} onValueChange={selectCategory} className="min-w-0 gap-2">
        <TabsList variant="line" className="max-w-full flex-wrap group-data-[orientation=horizontal]/tabs:h-auto">
          {CATEGORIES.map(category => <TabsTrigger key={category} value={category} data-testid={`local-pending-tab-${category}`}>
            {t(`remote.pending.tab.${category}`)}
          </TabsTrigger>)}
        </TabsList>
        <TabsContent value={active} className="min-w-0 outline-none">
          <PendingPageView page={page} category={active} taskIndex={taskIndex} runs={runs} onSelectRun={onSelectRun}
            continueError={continueFailure?.category === active ? continueFailure.error : null}
            continuingKey={continuingKey} onContinue={target => void continueSubmission(target)}
            onRevise={openRevision} onManualCheck={openManualCheck}
            onView={openViewing} onRetryFirst={() => void loadFirst(active)} onRefresh={() => void refreshActive()}
            onMore={cursor => void loadMore(active, cursor)} />
        </TabsContent>
      </Tabs>
    </section>
    {viewing && <RemotePendingDraftSheet
      key={JSON.stringify([workspaceId, bindingGeneration, viewing.registrationId, viewing.item.remoteTaskId,
        viewing.item.operationId, viewing.item.revision, viewing.item.step, viewing.item.field ?? null, viewing.item.ordinal ?? null])}
      workspaceId={workspaceId}
      bindingGeneration={bindingGeneration}
      registrationId={viewing.registrationId ?? undefined}
      item={viewing.item}
      identity={viewing.identity}
      onClose={() => setViewing(null)}
      onStale={onDraftStale}
      onAccessLost={reason => onAccessLostRef.current(reason)}
    />}
    {revisionTarget && (() => {
      const locator: RemoteQueueLocator = {
        workspaceId,
        bindingGeneration,
        runtimeId: revisionTarget.runtimeId,
        registrationId: revisionTarget.registrationId,
        remoteTaskId: revisionTarget.item.remoteTaskId,
      };
      return <RemoteDeliveryRevisionSheet
        key={JSON.stringify([workspaceId, bindingGeneration, revisionTarget.runtimeId,
          revisionTarget.registrationId, revisionTarget.item.remoteTaskId, revisionTarget.item.operationId,
          revisionTarget.item.revision])}
        locator={locator}
        revision={revisionTarget.item.revision}
        operationId={revisionTarget.item.operationId}
        onClose={() => setRevisionTarget(null)}
        onStale={() => {
          setRevisionTarget(null);
          void refreshActive();
        }}
        onSaved={delivery => {
          const saved = { locator, revision: delivery.revision };
          setRevisionTarget(null);
          setSavedRevisions(previous => [
            ...previous.filter(item => !(item.locator.remoteTaskId === locator.remoteTaskId
              && item.revision === saved.revision)),
            saved,
          ]);
          reviewSettledRef.current = false;
          setReviewingSaved(saved);
        }}
        onAccessLost={reason => onAccessLostRef.current(reason)}
      />;
    })()}
    {manualCheckTarget && (() => {
      const locator: RemoteQueueLocator = {
        workspaceId,
        bindingGeneration,
        runtimeId: manualCheckTarget.runtimeId,
        registrationId: manualCheckTarget.registrationId,
        remoteTaskId: manualCheckTarget.item.remoteTaskId,
      };
      return <RemotePendingManualCheckDialog
        key={JSON.stringify([workspaceId, bindingGeneration, locator.runtimeId, locator.registrationId,
          locator.remoteTaskId, manualCheckTarget.item.operationId, manualCheckTarget.item.revision])}
        locator={locator}
        operationId={manualCheckTarget.item.operationId}
        revision={manualCheckTarget.item.revision}
        onClose={() => setManualCheckTarget(null)}
        onRecorded={() => {
          const target = manualCheckTarget;
          setManualCheckTarget(null);
          if (!target || target.registrationId !== registrationId) return;
          void refreshActive();
        }}
        onAccessLost={reason => onAccessLostRef.current(reason)}
      />;
    })()}
    {reviewingSaved && <RemoteDeliveryReviewSheet
      key={JSON.stringify([reviewingSaved.locator, reviewingSaved.revision])}
      locator={reviewingSaved.locator}
      revision={reviewingSaved.revision}
      onClose={() => {
        setReviewingSaved(null);
        if (!reviewSettledRef.current) void refreshActive();
        reviewSettledRef.current = false;
      }}
      onStale={() => {
        reviewSettledRef.current = true;
        setReviewingSaved(null);
        setSavedRevisions(previous => previous.filter(item => item !== reviewingSaved));
        void refreshActive();
      }}
      onSubmitted={() => {
        reviewSettledRef.current = true;
        setReviewingSaved(null);
        setSavedRevisions(previous => previous.filter(item => item !== reviewingSaved));
        void refreshActive();
      }}
      onAccessLost={reason => onAccessLostRef.current(reason)}
    />}
  </>;
});

function PendingPageView({ page, category, taskIndex, runs, onSelectRun, onView, onContinue, onRevise, onManualCheck,
  continuingKey, continueError, onRetryFirst, onRefresh, onMore }: {
  page: CategoryPage;
  category: LocalPendingCategory;
  taskIndex: Map<string, TaskIdentity>;
  runs?: ReadonlyMap<string, RemoteTaskVm>;
  onSelectRun?: (projectId: string, taskId: string, runId: string) => void;
  onView: (item: SubmissionItem, identity?: TaskIdentity) => void;
  onContinue: (target: ContinueSubmissionTarget) => void;
  onRevise: (target: RevisionTarget) => void;
  onManualCheck: (target: ManualCheckTarget) => void;
  continuingKey: string | null;
  continueError: unknown;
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
  const continueItem = (item: SubmissionItem) => {
    if (page.runtimeId === null || page.registrationId === null) return;
    onContinue({ category, runtimeId: page.runtimeId, registrationId: page.registrationId, item });
  };
  const reviseItem = (item: SubmissionItem) => {
    if (page.runtimeId === null || page.registrationId === null) return;
    onRevise({ runtimeId: page.runtimeId, registrationId: page.registrationId, item });
  };
  const manualCheckItem = (item: SubmissionItem) => {
    if (page.runtimeId === null || page.registrationId === null) return;
    onManualCheck({ runtimeId: page.runtimeId, registrationId: page.registrationId, item });
  };
  return <div className="min-w-0">
    {continueError !== null && <p role="alert" data-testid="local-pending-continue-error"
      className="min-w-0 break-words py-2 text-sm text-destructive [overflow-wrap:anywhere]">
      {displayAppError(t, continueError)}
    </p>}
    {page.refreshError && <div className="flex flex-wrap items-center justify-center gap-2 py-2 text-sm">
      <p role="alert" className={page.refreshError === 'unavailable' ? 'text-muted-foreground' : 'text-destructive'}>
        {t(page.refreshError === 'unavailable' ? 'remote.pending.unavailable' : 'remote.pending.loadFailed')}
      </p>
      <Button size="sm" variant="outline" data-testid="local-pending-refresh-retry" onClick={onRefresh}>{t('common.retry')}</Button>
    </div>}
    {page.items.length > 0 && <PendingItems items={page.items} category={category}
      runtimeId={page.runtimeId} registrationId={page.registrationId} taskIndex={taskIndex} runs={runs}
      onSelectRun={onSelectRun} onView={onView} onContinue={continueItem} onRevise={reviseItem}
      onManualCheck={manualCheckItem} continuingKey={continuingKey} refreshing={page.refreshing} />}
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

function PendingItems({ items, category, runtimeId, registrationId, taskIndex, runs, onSelectRun, onView,
  onContinue, onRevise, onManualCheck, continuingKey, refreshing }: {
  items: LocalPendingItemVm[];
  category: LocalPendingCategory;
  runtimeId: string | null;
  registrationId: string | null;
  taskIndex: Map<string, TaskIdentity>;
  runs?: ReadonlyMap<string, RemoteTaskVm>;
  onSelectRun?: (projectId: string, taskId: string, runId: string) => void;
  onView: (item: SubmissionItem, identity?: TaskIdentity) => void;
  onContinue: (item: SubmissionItem) => void;
  onRevise: (item: SubmissionItem) => void;
  onManualCheck: (item: SubmissionItem) => void;
  continuingKey: string | null;
  refreshing: boolean;
}) {
  return <ul className="divide-y divide-border/60">
    {items.map(item => <PendingItem key={item.remoteTaskId} item={item} category={category}
      runtimeId={runtimeId} registrationId={registrationId} identity={taskIndex.get(item.remoteTaskId)}
      runs={runs} onSelectRun={onSelectRun} onView={onView} onContinue={onContinue} onRevise={onRevise}
      onManualCheck={onManualCheck} continuingKey={continuingKey} refreshing={refreshing} />)}
  </ul>;
}

function PendingItem({ item, category, runtimeId, registrationId, identity, runs, onSelectRun, onView,
  onContinue, onRevise, onManualCheck, continuingKey, refreshing }: {
  item: LocalPendingItemVm;
  category: LocalPendingCategory;
  runtimeId: string | null;
  registrationId: string | null;
  identity?: TaskIdentity;
  runs?: ReadonlyMap<string, RemoteTaskVm>;
  onSelectRun?: (projectId: string, taskId: string, runId: string) => void;
  onView: (item: SubmissionItem, identity?: TaskIdentity) => void;
  onContinue: (item: SubmissionItem) => void;
  onRevise: (item: SubmissionItem) => void;
  onManualCheck: (item: SubmissionItem) => void;
  continuingKey: string | null;
  refreshing: boolean;
}) {
  const { t } = useTranslation();
  if (item.kind === 'corrupt') {
    return <li data-testid={`local-pending-item-${item.remoteTaskId}`}
      className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1.5 py-2">
      <PendingTaskLabel remoteTaskId={item.remoteTaskId} identity={identity} />
      <span className="text-xs text-muted-foreground">{t('remote.pending.corrupt')}</span>
    </li>;
  }
  const field = item.step === 'upload' && item.field ? ` (${item.field})` : '';
  const ordinal = item.step === 'create_defect' && item.ordinal !== undefined ? ` #${item.ordinal}` : '';
  const run = runs?.get(item.remoteTaskId);
  const runTarget = run?.projectId?.trim() && run.localTaskId?.trim() && run.runId?.trim() ? run : undefined;
  const continuing = continuingKey === submissionContinueKey(category, item);
  return <li data-testid={`local-pending-item-${item.remoteTaskId}`}
    className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-1.5 py-2">
    <PendingTaskLabel remoteTaskId={item.remoteTaskId} identity={identity} />
    <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
      <Badge variant="secondary" className="text-xs font-normal">{t(`remote.pending.state.${item.state}`)}</Badge>
      <span className="min-w-0 break-words">{t(`remote.pending.step.${item.step}`)}{field}{ordinal}</span>
      <span className="tabular-nums">{t('remote.pending.revision', { revision: item.revision })}</span>
    </div>
    <div className="flex shrink-0 flex-wrap items-center gap-x-2 gap-y-1">
      {category === 'continue' && item.state === 'ready' && runtimeId !== null && registrationId !== null
        && <Button type="button" variant="outline" size="sm"
          data-testid={`local-pending-continue-${item.remoteTaskId}`}
          disabled={continuingKey !== null || refreshing}
          onClick={() => onContinue(item)}>
          {continuing ? <><Loader2 className="animate-spin" />{t('remote.pending.continuing')}</>
            : <><Play />{t('remote.pending.continueAction')}</>}
        </Button>}
      {category === 'revise' && item.step !== 'upload' && runtimeId !== null && registrationId !== null
        && <Button type="button" variant="outline" size="sm"
          data-testid={`local-pending-revise-${item.remoteTaskId}`}
          disabled={refreshing}
          onClick={() => onRevise(item)}>
          <Pencil />{t('remote.pending.reviseAction')}
        </Button>}
      {category === 'verify' && runtimeId !== null && registrationId !== null
        && <Button type="button" variant="outline" size="sm"
          data-testid={`local-pending-manual-check-${item.remoteTaskId}`}
          disabled={refreshing}
          onClick={() => onManualCheck(item)}>
          <Check />{t('remote.pending.manualCheckAction')}
        </Button>}
      {runTarget && onSelectRun && <Button type="button" variant="ghost" size="sm"
        data-testid={`local-pending-open-${item.remoteTaskId}`}
        onClick={() => onSelectRun(runTarget.projectId!, runTarget.localTaskId!, runTarget.runId!)}>
        <MessageSquare />{t('remote.board.openRun')}
      </Button>}
      <Button type="button" variant="ghost" size="sm"
        data-testid={`local-pending-view-${item.remoteTaskId}`}
        onClick={() => onView(item, identity)}>
        <Eye />{t('remote.pending.view')}
      </Button>
    </div>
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
