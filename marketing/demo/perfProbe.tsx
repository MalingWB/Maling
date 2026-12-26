// Collection probe for the remote-task performance baseline. Active only when
// the demo URL carries `perf=`; it renders nothing and changes no product code.
import { useLayoutEffect } from 'react';
import type { ProfilerOnRenderCallback } from 'react';
import type { RuntimeApi } from '@/api/client';
import type { DesktopLanguage, LocalPendingQuery, RemoteQueueLocator, RemoteTaskBoardQuery, RemoteTaskOptionsQuery } from '@/types';
import {
  PERF_METHODS, PERF_PAGE_SIZE, canonicalJson, createPerfDataset, responseBytes,
  type PerfConfig, type PerfDataset, type PerfMethod,
} from './perfBoard';

const SEARCH_TEXT = 'GB-100';
const KEY_INTERVAL_MS = 40;
const BURST_CLICKS = 20;
const BURST_UPDATES = 30;
const BURST_WINDOW_MS = 100;
const FILTERS = ['queued', 'running', 'finished', 'all'] as const;
const TASK_ROW_PREFIX = 'remote-task-';
const GROUP_PREFIX = 'remote-group-';

export interface PerfCall {
  id: number; method: PerfMethod; key: string; start: number; end: number | null; latencyMs: number; cold: boolean;
  bytes: number; ok: boolean; error: string | null;
}
/** How many task rows React rendered, read from the Fiber tree behind the row DOM nodes. */
export interface RowScope { rowsTotal: number; rowsPropsReplaced: number; rowsAdded: number; rowsRemoved: number }
export interface PerfCommit {
  phase: string; actualDuration: number; baseDuration: number; startTime: number; commitTime: number; at: number;
  step: string; rows?: RowScope;
}
export interface PerfSnapshot {
  config: PerfConfig; at: number; calls: number; bytes: number; inFlight: number; maxInFlight: number;
  /** Calls are counted when issued; bytes and errors when the response settles. */
  methods: Partial<Record<PerfMethod, { calls: number; bytes: number; errors: number; maxInFlight: number; inFlight: number }>>;
  /** One entry per distinct method + normalized arguments. */
  keys: { key: string; calls: number; maxInFlight: number; inFlight: number }[];
  log: PerfCall[]; commits: PerfCommit[];
}
export interface PerfApi {
  readonly config: PerfConfig;
  /** Deep copy of the counters accumulated since the last reset. */
  snapshot(): PerfSnapshot;
  /** Drops calls, commits and per-method counters. Calls already in flight keep their concurrency slot. */
  reset(): void;
  /** Delivers one `remote-tasks-updated` notification to the board's live subscription; returns the listeners reached. */
  emitUpdate(): number;
  /** Changes one synthetic task's status, so the next read reports a changed row. */
  setTaskStatus(remoteTaskId: string, status: string | null): void;
  /** Runs the collection protocol step by step and returns a JSON-safe report. */
  run(): Promise<PerfReport>;
}
export interface PerfReport {
  version: 1;
  config: PerfConfig;
  environment: Record<string, unknown>;
  dataset: PerfDataset['stats'];
  firstScreen: unknown;
  steps: Record<string, unknown>;
  notes: string[];
  failures: { step: string; error: string }[];
  startedAt: number; finishedAt: number;
}

declare global { interface Window { __gbPerf?: PerfApi; __gbPerfLastReport?: PerfReport } }

type Listener = (origin?: string | null, historyWorkspaceId?: string) => void;
type DomCounts = Record<string, number>;
type Fiber = {
  return: Fiber | null; alternate: Fiber | null; memoizedProps: unknown; actualDuration?: number;
  stateNode?: { current?: unknown } | null;
};
type MethodStats = { calls: number; bytes: number; errors: number; maxInFlight: number; inFlight: number };
interface FirstScreen {
  pageMountAt: number | null; boardMountAt: number | null; firstRowDomAt: number | null; firstRowFrameAt: number | null;
  frameByRaf: boolean; captured: null | { atFirstRow: PerfSnapshot; dom: DomCounts };
}

// ── probe state ─────────────────────────────────────────────────────────────
const now = () => performance.now();
const sleep = (ms: number) => new Promise<void>(resolve => { setTimeout(resolve, ms); });
function round(value: number): number;
function round(value: number | null | undefined): number | null;
function round(value: number | null | undefined) { return value == null ? null : Math.round(value * 100) / 100; }
const describe = (error: unknown) => (error instanceof Error ? error.message : JSON.stringify(error) ?? String(error));
const byId = (testid: string) => document.querySelector<HTMLElement>(`[data-testid="${testid}"]`);
const count = (prefix: string) => document.querySelectorAll(`[data-testid^="${prefix}"]`).length;
function domCounts(): DomCounts {
  return {
    groups: count(GROUP_PREFIX), rows: count(TASK_ROW_PREFIX), pendingItems: count('local-pending-item-'),
    localRunButtons: count('remote-local-'),
  };
}

let config: PerfConfig = { tasks: 0, latencyMs: 0, coldMs: 0 };
let dataset: PerfDataset;
let language: DesktopLanguage = 'zh-cn';
let coldUsed = false;
let gate: Promise<void> | null = null;
let release: (() => void) | null = null;
let profilerSeen = false;
let running = false;
const listeners = new Set<Listener>();
const firstScreen: FirstScreen = {
  pageMountAt: null, boardMountAt: null, firstRowDomAt: null, firstRowFrameAt: null, frameByRaf: true, captured: null,
};
// While armed, every commit records how many task rows received new props.
let rowWatch: Map<string, Set<object>> | null = null;

// hold() keeps responses queued, so a burst of triggers lands inside one in-flight window.
const hold = () => { gate = new Promise<void>(resolve => { release = resolve; }); };
const releaseHeld = () => { const open = release; release = null; gate = null; open?.(); };
// The application re-renders on the same event and passes the page a new
// callback; the demo page reproduces that through these redraw listeners.
const parentRedraws = new Set<() => void>();
export function subscribePerfParentRedraw(listener: () => void): () => void {
  parentRedraws.add(listener);
  return () => { parentRedraws.delete(listener); };
}
const emitUpdate = () => {
  for (const listener of [...listeners]) listener();
  for (const redraw of [...parentRedraws]) redraw();
  return listeners.size;
};

// ── counters ────────────────────────────────────────────────────────────────
let sequence = 0;
const metrics = {
  generation: 0,
  calls: [] as (PerfCall & { generation: number })[],
  commits: [] as PerfCommit[],
  methods: {} as NonNullable<PerfSnapshot['methods']>,
  keys: new Map<string, { calls: number; maxInFlight: number; inFlight: number }>(),
  inFlight: 0,
  step: '',
  reset() {
    ++this.generation;
    this.calls = [];
    this.commits = [];
    // A request already in flight still owns its concurrency slot.
    const keep = (stats: MethodStats) => ({ calls: 0, bytes: 0, errors: 0, maxInFlight: 0, inFlight: stats.inFlight });
    this.methods = Object.fromEntries(Object.entries(this.methods).filter(([, stats]) => stats.inFlight > 0).map(([name, stats]) => [name, keep(stats)]));
    for (const [key, entry] of this.keys) {
      if (entry.inFlight === 0) this.keys.delete(key);
      else { entry.calls = 0; entry.maxInFlight = 0; }
    }
  },
  begin(method: PerfMethod, key: string, latencyMs: number, cold: boolean) {
    const entry = this.keys.get(key) ?? { calls: 0, maxInFlight: 0, inFlight: 0 };
    const stats: MethodStats = this.methods[method] ?? { calls: 0, bytes: 0, errors: 0, maxInFlight: 0, inFlight: 0 };
    this.keys.set(key, entry);
    this.methods[method] = stats;
    entry.inFlight++; stats.inFlight++; this.inFlight++;
    entry.maxInFlight = Math.max(entry.maxInFlight, entry.inFlight);
    stats.maxInFlight = Math.max(stats.maxInFlight, stats.inFlight);
    entry.calls++; stats.calls++;
    const call = { id: ++sequence, method, key, start: now(), end: null, latencyMs, cold, bytes: 0, ok: false, error: null, generation: this.generation };
    this.calls.push(call);
    return call;
  },
  end(call: PerfCall & { generation: number }, bytes: number, error: unknown) {
    const entry = this.keys.get(call.key);
    if (entry) entry.inFlight--;
    const stats = this.methods[call.method];
    if (stats) stats.inFlight--;
    this.inFlight--;
    // A call issued before the last reset is not reported.
    if (call.generation !== this.generation) return;
    if (stats) { stats.bytes += bytes; if (error !== null) stats.errors++; }
    call.end = now(); call.bytes = bytes; call.ok = error === null;
    call.error = error === null ? null
      : error && typeof error === 'object' && 'code' in error ? String((error as { code: unknown }).code) : describe(error);
  },
  snapshot(): PerfSnapshot {
    return structuredClone({
      config: { ...config }, at: now(), calls: this.calls.length,
      bytes: this.calls.reduce((sum, call) => sum + call.bytes, 0), inFlight: this.inFlight,
      maxInFlight: Math.max(0, ...[...this.keys.values()].map(entry => entry.maxInFlight)),
      methods: this.methods,
      keys: [...this.keys].map(([key, entry]) => ({ key, calls: entry.calls, maxInFlight: entry.maxInFlight, inFlight: entry.inFlight })),
      log: this.calls.map(({ generation: _generation, ...call }) => ({ ...call, start: round(call.start), end: round(call.end) })),
      commits: this.commits,
    });
  },
};
const callsOf = (snapshot: PerfSnapshot, method: PerfMethod) => snapshot.methods[method]?.calls ?? 0;
const maxInFlightOf = (snapshot: PerfSnapshot, method: PerfMethod) =>
  Math.max(0, ...snapshot.keys.filter(entry => entry.key.startsWith(`${method}|`)).map(entry => entry.maxInFlight));
const commitsOf = (commits: PerfCommit[]) => ({
  count: commits.length, actualDurationSum: round(commits.reduce((sum, commit) => sum + commit.actualDuration, 0)),
  actualDurationMax: round(Math.max(0, ...commits.map(commit => commit.actualDuration))),
});
/** The part of a snapshot that explains a step; timestamps become relative to the step start. */
function compact(snapshot: PerfSnapshot, origin: number) {
  const relative = (value: number | null): number | null => (value === null ? null : round(value - origin));
  return {
    calls: snapshot.calls, bytes: snapshot.bytes, methods: snapshot.methods,
    keys: snapshot.keys.filter(entry => entry.calls > 0),
    log: snapshot.log.map(call => ({ ...call, start: relative(call.start), end: relative(call.end) })),
    commits: snapshot.commits.map(commit => ({ ...commit, at: relative(commit.at) })),
  };
}

// ── DOM and interaction helpers ─────────────────────────────────────────────
async function waitFor(predicate: () => boolean, timeoutMs: number, label: string) {
  const start = now();
  while (!predicate()) {
    if (now() - start > timeoutMs) throw new Error(`Timed out waiting for ${label}`);
    await sleep(10);
  }
}
function refreshButton(): HTMLButtonElement | null {
  const toolbar = byId('remote-board-toolbar');
  if (!toolbar) return null;
  // The toolbar ends with the refresh button, after the pickers and the search.
  return [...toolbar.querySelectorAll('button')].at(-1) ?? null;
}
/** Every tracked request answered and the board no longer busy. */
async function idle() {
  let stable = 0;
  const start = now();
  while (now() - start < 15_000) {
    await sleep(16);
    const button = refreshButton();
    if (metrics.inFlight === 0 && button && !button.disabled) { if (++stable >= 2) return; } else stable = 0;
  }
  throw new Error('Board did not settle within 15s');
}
async function click(testid: string) {
  const element = byId(testid);
  if (!element || (element as HTMLButtonElement).disabled) throw new Error(`Missing or disabled ${testid}`);
  element.click();
  await idle();
}
// Radix Tabs switch on a primary mousedown (or Enter), not on a synthetic click.
async function activateTab(testid: string) {
  const tab = byId(testid);
  if (!tab) throw new Error(`Missing ${testid}`);
  if (tab.getAttribute('aria-selected') !== 'true') {
    tab.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
    try { await waitFor(() => tab.getAttribute('aria-selected') === 'true', 500, testid); } catch {
      tab.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await waitFor(() => tab.getAttribute('aria-selected') === 'true', 2_000, testid);
    }
  }
  await idle();
}
// Wait for the previous popover to unmount and for the current options page to settle.
async function chooseOption(testid: string, pick: (options: HTMLElement[]) => HTMLElement | undefined) {
  await waitFor(() => document.querySelectorAll('[role="option"]').length === 0
    && byId(testid)?.matches('button:enabled') === true, 8_000, `ready ${testid}`);
  const trigger = byId(testid)!;
  trigger.focus();
  trigger.click();
  await waitFor(() => trigger.getAttribute('aria-expanded') === 'true' && document.querySelectorAll('[role="option"]').length > 0, 8_000, `open ${testid}`);
  const option = pick([...document.querySelectorAll<HTMLElement>('[role="option"]')]);
  if (!option) throw new Error(`Option not found in ${testid}`);
  option.click();
  // Radix restores focus after the exit animation. Opening another popover before
  // that callback runs would dismiss it immediately as a focus-outside event.
  await waitFor(() => trigger.getAttribute('aria-expanded') === 'false'
    && document.activeElement === trigger && !document.querySelector('[role="option"]'), 8_000, `close ${testid}`);
  await idle();
}
function setValue(input: HTMLInputElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
  input.dispatchEvent(new Event('input', { bubbles: true }));
}
function observeRows() {
  const counts = { taskRowsAdded: 0, taskRowsRemoved: 0, groupsAdded: 0, groupsRemoved: 0 };
  const testid = (node: Node) => (node instanceof Element ? node.getAttribute('data-testid') ?? '' : '');
  const add = (node: Node, sign: 'Added' | 'Removed') => {
    const id = testid(node);
    if (id.startsWith(TASK_ROW_PREFIX)) counts[`taskRows${sign}`]++;
    else if (id.startsWith(GROUP_PREFIX)) {
      counts[`groups${sign}`]++;
      counts[`taskRows${sign}`] += (node as Element).querySelectorAll(`[data-testid^="${TASK_ROW_PREFIX}"]`).length;
    }
  };
  const observer = new MutationObserver(records => {
    for (const record of records) {
      record.addedNodes.forEach(node => add(node, 'Added'));
      record.removedNodes.forEach(node => add(node, 'Removed'));
    }
  });
  observer.observe(document.body, { childList: true, subtree: true });
  return { counts, stop: () => observer.disconnect() };
}

// ── row scope through the Fiber tree ────────────────────────────────────────
const hostFiber = (element: Element): Fiber | null => {
  const key = Object.keys(element).find(name => name.startsWith('__reactFiber$'));
  return key ? ((element as unknown as Record<string, Fiber | undefined>)[key] ?? null) : null;
};
const isTaskRow = (props: unknown): props is Record<string, object> => {
  const task = (props as { task?: { remoteTaskId?: unknown } } | null)?.task;
  return !!props && typeof props === 'object' && !!task && typeof task === 'object' && typeof task.remoteTaskId === 'string'
    && 'registration' in props && 'onSelectTask' in props;
};
function taskRow(fiber: Fiber): Fiber | null {
  for (let node: Fiber | null = fiber, depth = 0; node && depth < 6; node = node.return, depth++) {
    if (isTaskRow(node.memoizedProps)) return node;
  }
  return null;
}
function currentTree(fiber: Fiber): Fiber {
  let root = fiber;
  while (root.return) root = root.return;
  return root.stateNode?.current === root ? fiber : fiber.alternate ?? fiber;
}
/** Props objects of both alternates of every visible row: a bailout keeps them, a render adds one. */
function rowProps(): Map<string, Set<object>> {
  const rows = new Map<string, Set<object>>();
  for (const element of document.querySelectorAll<HTMLElement>(`[data-testid^="${TASK_ROW_PREFIX}"]`)) {
    const fiber = hostFiber(element);
    const row = fiber && taskRow(fiber);
    if (!row) continue;
    const props = new Set<object>();
    for (const node of [row, row.alternate]) if (node && isTaskRow(node.memoizedProps)) props.add(node.memoizedProps);
    rows.set(element.dataset.testid ?? '', props);
  }
  return rows;
}
function compareRows(before: Map<string, Set<object>>, after = rowProps()): RowScope {
  const scope: RowScope = { rowsTotal: after.size, rowsPropsReplaced: 0, rowsAdded: 0, rowsRemoved: 0 };
  for (const [id, props] of after) {
    const previous = before.get(id);
    if (!previous) scope.rowsAdded++;
    else if ([...props].some(candidate => !previous.has(candidate))) scope.rowsPropsReplaced++;
  }
  for (const id of before.keys()) if (!after.has(id)) scope.rowsRemoved++;
  return scope;
}
/** `actualDuration` exists on fibers only in a profiling build of React. */
function rowDurations() {
  let total = 0, timed = 0, positive = 0;
  for (const element of document.querySelectorAll<HTMLElement>(`[data-testid^="${TASK_ROW_PREFIX}"]`)) {
    const fiber = hostFiber(element);
    const row = fiber && taskRow(currentTree(fiber));
    if (!row) continue;
    total++;
    if (typeof row.actualDuration === 'number') { timed++; if (row.actualDuration > 0) positive++; }
  }
  return { rowsTotal: total, rowsTimed: timed, rowsWithPositiveDuration: positive, rowScopeAvailable: total > 0 && timed === total };
}

// ── commits ─────────────────────────────────────────────────────────────────
/** `<Profiler onRender>` handler of the perf-wrapped remote task page. Fires only in a profiling build of React. */
export const perfOnRender: ProfilerOnRenderCallback = (_id, phase, actualDuration, baseDuration, startTime, commitTime) => {
  profilerSeen = true;
  const commit: PerfCommit = { phase, actualDuration, baseDuration, startTime, commitTime, at: now(), step: metrics.step };
  if (rowWatch) { const after = rowProps(); commit.rows = compareRows(rowWatch, after); rowWatch = after; }
  metrics.commits.push(commit);
};

/** Marks when the remote task page mounts. Rendered inside the perf Profiler only. */
export function PerfMountMark() {
  // Mount-only: a Suspense-hidden tree mounts its layout effects again once revealed.
  useLayoutEffect(() => { firstScreen.pageMountAt = now(); }, []);
  return null;
}

// ── first row ───────────────────────────────────────────────────────────────
function armFirstScreen() {
  const has = (node: Node, prefix: string) => node instanceof Element
    && ((node.getAttribute('data-testid') ?? '').startsWith(prefix) || !!node.querySelector(`[data-testid^="${prefix}"]`));
  const frame = () => {
    if (firstScreen.firstRowFrameAt !== null) return;
    firstScreen.firstRowFrameAt = now();
    firstScreen.captured = { atFirstRow: metrics.snapshot(), dom: domCounts() };
  };
  const observer = new MutationObserver(records => {
    for (const record of records) {
      for (const node of record.addedNodes) {
        if (firstScreen.boardMountAt === null && has(node, 'remote-board-')) firstScreen.boardMountAt = now();
        if (firstScreen.firstRowDomAt === null && has(node, TASK_ROW_PREFIX)) {
          firstScreen.firstRowDomAt = now();
          observer.disconnect();
          requestAnimationFrame(frame);
          // A hidden or throttled tab never animates; fall back to a timer.
          setTimeout(() => { if (firstScreen.firstRowFrameAt === null) { firstScreen.frameByRaf = false; frame(); } }, 1_000);
          return;
        }
      }
    }
  });
  observer.observe(document.body, { childList: true, subtree: true });
}

// ── protocol steps ──────────────────────────────────────────────────────────
async function firstScreenStep() {
  const deadline = now() + 10_000;
  while (!firstScreen.captured && now() < deadline) await sleep(16);
  const captured = firstScreen.captured;
  await idle();
  const at = firstScreen.firstRowFrameAt ?? firstScreen.firstRowDomAt;
  const since = (from: number | null) => (at !== null && from !== null ? round(at - from) : null);
  return {
    navToFirstRowMs: round(at), mountToFirstRowMs: since(firstScreen.boardMountAt), pageMountToFirstRowMs: since(firstScreen.pageMountAt),
    frameByRaf: firstScreen.frameByRaf,
    timelineMs: {
      pageMount: round(firstScreen.pageMountAt), boardMount: round(firstScreen.boardMountAt), firstRowDom: round(firstScreen.firstRowDomAt),
      firstRowFrame: round(firstScreen.firstRowFrameAt),
    },
    firstRequest: captured ? captured.atFirstRow.log[0] ?? null : null,
    atFirstRow: captured ? compact(captured.atFirstRow, 0) : null,
    domAtFirstRow: captured?.dom ?? null, domSettled: domCounts(), settled: compact(metrics.snapshot(), 0),
  };
}

async function groupContinuationStep() {
  const origin = now();
  const pages = [];
  for (let page = 0; page < 2; page++) {
    const mutations = observeRows();
    await click('remote-more-groups');
    mutations.stop();
    pages.push({ dom: domCounts(), mutations: mutations.counts });
  }
  const snapshot = metrics.snapshot();
  return {
    clicks: 2, groupPagesLoaded: 3, boardRequests: callsOf(snapshot, 'getRemoteTaskBoard'), dom: domCounts(), pages,
    requests: compact(snapshot, origin),
  };
}

async function taskContinuationStep() {
  const origin = now();
  const bigIssueId = dataset.stats.bigIssueId;
  if (!bigIssueId) throw new Error('Dataset has no big issue');
  const groupRows = () => byId(`remote-group-${bigIssueId}`)?.querySelectorAll(`[data-testid^="${TASK_ROW_PREFIX}"]`).length ?? 0;
  const pages = [{ groupRows: groupRows() }];
  for (let page = 0; page < 2; page++) {
    await click(`remote-more-tasks-${bigIssueId}`);
    pages.push({ groupRows: groupRows() });
  }
  const snapshot = metrics.snapshot();
  return {
    bigIssueId, clicks: 2, taskPagesLoaded: 3, groupRowsInDom: groupRows(), boardRequests: callsOf(snapshot, 'getRemoteTaskBoard'), pages,
    requests: compact(snapshot, origin),
  };
}

async function localPendingStep() {
  const origin = now();
  const itemsBeforeMore = count('local-pending-item-');
  await click('local-pending-more');
  const itemsAfterMore = count('local-pending-item-');
  const snapshot = metrics.snapshot();
  const reads = snapshot.log.filter(call => call.method === 'listLocalPendingSubmissions')
    .map(call => ({ category: /"category":"(\w+)"/.exec(call.key)?.[1], continuation: /"cursor":"perf-c1:/.test(call.key), bytes: call.bytes }));
  // Every list is read on entry; the one "more" continues each list that still has a cursor.
  const categories = [...new Set(reads.map(read => read.category))].map(category => ({
    category, firstPages: reads.filter(read => read.category === category && !read.continuation).length,
    continuations: reads.filter(read => read.category === category && read.continuation).length,
  }));
  return {
    itemsBeforeMore, itemsAfterMore, categories, pendingRequests: callsOf(snapshot, 'listLocalPendingSubmissions'),
    boardRequests: callsOf(snapshot, 'getRemoteTaskBoard'), reads, requests: compact(snapshot, origin),
  };
}

async function optionsStep() {
  const origin = now();
  const projectName = dataset.projectName(dataset.stats.bigProjectId);
  if (!projectName) throw new Error('Dataset has no project names');
  const sofar = () => {
    const snapshot = metrics.snapshot();
    return { optionsRequests: callsOf(snapshot, 'getRemoteTaskOptions'), boardRequests: callsOf(snapshot, 'getRemoteTaskBoard') };
  };
  await chooseOption('remote-board-project', options => options.find(option => option.textContent === projectName));
  const afterProject = sofar();
  // The trailing option is "more": the next page of release plans.
  await chooseOption('remote-board-plan', options => options.at(-1));
  const afterPlans = sofar();
  // Back to every project, so the later steps run on the unfiltered board.
  await chooseOption('remote-board-project', options => options[0]);
  const snapshot = metrics.snapshot();
  return {
    project: projectName, planPageSize: PERF_PAGE_SIZE.options, planPagesLoaded: 2, afterProject, afterPlans,
    optionsRequests: callsOf(snapshot, 'getRemoteTaskOptions'), boardRequests: callsOf(snapshot, 'getRemoteTaskBoard'),
    requests: compact(snapshot, origin),
  };
}

async function typingStep() {
  const input = byId('task-search-input') as HTMLInputElement | null;
  if (!input) throw new Error('Missing task-search-input');
  await idle();
  const origin = now();
  const before = rowProps();
  const mutations = observeRows();
  const keys: { char: string; dispatchMs: number | null }[] = [];
  let value = '';
  for (const char of SEARCH_TEXT) {
    value += char;
    const started = now();
    setValue(input, value);
    keys.push({ char, dispatchMs: round(now() - started) });
    await sleep(KEY_INTERVAL_MS);
  }
  const typedAt = now();
  const during = metrics.snapshot();
  const typing = {
    chars: SEARCH_TEXT, intervalMs: KEY_INTERVAL_MS, windowMs: round(typedAt - origin), keys,
    commits: commitsOf(during.commits), boardRequests: callsOf(during, 'getRemoteTaskBoard'), rows: compareRows(before),
    domMutations: { ...mutations.counts },
  };
  // The search is debounced past the last keystroke; wait for its request.
  const beforeSearch = callsOf(metrics.snapshot(), 'getRemoteTaskBoard');
  await waitFor(() => callsOf(metrics.snapshot(), 'getRemoteTaskBoard') > beforeSearch, 5_000, 'debounced search request');
  await idle();
  const searched = metrics.snapshot();
  const search = {
    commits: commitsOf(searched.commits.filter(commit => commit.at > typedAt)), boardRequests: callsOf(searched, 'getRemoteTaskBoard'),
    dom: domCounts(), domMutations: { ...mutations.counts },
  };
  const clearedAt = now();
  setValue(input, '');
  const beforeClear = callsOf(metrics.snapshot(), 'getRemoteTaskBoard');
  await waitFor(() => callsOf(metrics.snapshot(), 'getRemoteTaskBoard') > beforeClear, 5_000, 'debounced search clear');
  await idle();
  mutations.stop();
  const final = metrics.snapshot();
  return {
    typing, search,
    clear: {
      commits: commitsOf(final.commits.filter(commit => commit.at > clearedAt)),
      boardRequests: callsOf(final, 'getRemoteTaskBoard') - callsOf(searched, 'getRemoteTaskBoard'),
    },
    requests: compact(final, origin),
  };
}

async function filterSwitchStep() {
  const origin = now();
  const results = [];
  for (const filter of FILTERS) {
    metrics.reset();
    await activateTab(`remote-filter-${filter}`);
    const snapshot = metrics.snapshot();
    results.push({
      filter, boardRequests: callsOf(snapshot, 'getRemoteTaskBoard'), bytes: snapshot.bytes, commits: commitsOf(snapshot.commits),
      dom: domCounts(), requests: compact(snapshot, origin),
    });
  }
  return { results };
}

async function refreshBurstStep() {
  const origin = now();
  const button = refreshButton();
  if (!button) throw new Error('Missing refresh button');
  let clicksDelivered = 0, clicksBlocked = 0, updates = 0;
  hold();
  const started = now();
  try {
    for (let index = 0; index < BURST_CLICKS; index++) {
      if (button.disabled) clicksBlocked++;
      else { button.click(); clicksDelivered++; }
      emitUpdate(); updates++;
      // 10 extra updates make 30 in the same window.
      if (index < BURST_UPDATES - BURST_CLICKS) { emitUpdate(); updates++; }
      await sleep(BURST_WINDOW_MS / BURST_CLICKS);
    }
  } finally { releaseHeld(); }
  const burstWindowMs = now() - started;
  await idle();
  const snapshot = metrics.snapshot();
  return {
    clicksAttempted: BURST_CLICKS, clicksDelivered, clicksBlockedByDisabledButton: clicksBlocked, updates, burstWindowMs: round(burstWindowMs),
    boardRequests: callsOf(snapshot, 'getRemoteTaskBoard'), trackedRequestsUntilSettled: snapshot.calls,
    summaryRequests: callsOf(snapshot, 'getRemoteExecutionSummary'), settingsRequests: callsOf(snapshot, 'getMulticaSettings'),
    boardMaxInFlight: maxInFlightOf(snapshot, 'getRemoteTaskBoard'), requests: compact(snapshot, origin),
  };
}

async function refreshInFlightStep() {
  const origin = now();
  const boardInFlight = () => metrics.calls.filter(call => call.method === 'getRemoteTaskBoard' && call.end === null).length;
  hold();
  let boardInFlightAtSecondTrigger = 0;
  try {
    emitUpdate();
    await waitFor(() => boardInFlight() > 0, 1_000, 'first refresh in flight');
    await sleep(10);
    boardInFlightAtSecondTrigger = boardInFlight();
    emitUpdate();
  } finally { releaseHeld(); }
  await idle();
  const snapshot = metrics.snapshot();
  return {
    boardInFlightAtSecondTrigger, boardRequests: callsOf(snapshot, 'getRemoteTaskBoard'),
    boardMaxInFlight: maxInFlightOf(snapshot, 'getRemoteTaskBoard'), requests: compact(snapshot, origin),
  };
}

async function hiddenPauseStep() {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
  let updates = 0;
  try {
    for (let index = 0; index < 10; index++) { emitUpdate(); updates++; await sleep(5); }
  } finally { Reflect.deleteProperty(document, 'visibilityState'); }
  await sleep(50);
  const hidden = metrics.snapshot();
  metrics.reset();
  emitUpdate();
  await idle();
  const resumed = metrics.snapshot();
  return {
    updates, boardRequestsWhileHidden: callsOf(hidden, 'getRemoteTaskBoard'), summaryRequestsWhileHidden: callsOf(hidden, 'getRemoteExecutionSummary'),
    boardRequestsAfterResume: callsOf(resumed, 'getRemoteTaskBoard'), visibilityState: document.visibilityState,
    hidden: compact(hidden, hidden.log[0]?.start ?? 0), resumed: compact(resumed, resumed.log[0]?.start ?? 0),
  };
}

async function updateScopeStep() {
  const measure = async (change?: string) => {
    metrics.reset();
    const origin = now();
    const before = rowProps();
    const mutations = observeRows();
    rowWatch = before;
    try {
      if (change) dataset.setTaskStatus(change, 'running');
      emitUpdate();
      await idle();
      await sleep(50);
    } finally {
      if (change) dataset.setTaskStatus(change, null);
      rowWatch = null;
      mutations.stop();
    }
    const snapshot = metrics.snapshot();
    return {
      dom: domCounts(), boardRequests: callsOf(snapshot, 'getRemoteTaskBoard'),
      summaryRequests: callsOf(snapshot, 'getRemoteExecutionSummary'),
      commits: commitsOf(snapshot.commits), commitLog: compact(snapshot, origin).commits,
      rows: { method: 'fiber-props-identity', ...compareRows(before) }, durations: rowDurations(), domMutations: mutations.counts,
    };
  };
  // The board is a fresh first page here. Row keys are remote-task-<remoteTaskId>.
  const firstPageTarget = [...rowProps().keys()][0]?.slice(TASK_ROW_PREFIX.length);
  if (!firstPageTarget) throw new Error('No task row to change');
  const firstPageUnchanged = await measure();
  // A background refresh only updates known rows of the page it re-reads, so
  // the changed row is taken from the first page.
  const firstPageChanged = await measure(firstPageTarget);
  // Three group pages again, so the scope is also measured at the 40-group window cap.
  let preloadedGroupPages = 1;
  for (let page = 0; page < 2 && byId('remote-more-groups'); page++) { await click('remote-more-groups'); preloadedGroupPages++; }
  const windowUnchanged = await measure();
  return {
    profilerActive: profilerSeen,
    firstPage: { unchanged: firstPageUnchanged, changed: firstPageChanged, changedTask: firstPageTarget },
    window: { preloadedGroupPages, unchanged: windowUnchanged },
  };
}

const NOTES = [
  'Timestamps are performance.now() milliseconds since navigation start; inside a step they are relative to the step start.',
  'rows.rowsPropsReplaced counts task rows whose TaskRow fiber received a new props object. A row that is not memoized re-renders whenever its parent renders it; a row that bailed out keeps its props object.',
  'durations.* needs a profiling build of React (DEMO_PERF_PROFILING=1). Otherwise rowScopeAvailable is false, commits stay empty and profilerActive is false.',
  'refreshBurst holds server responses until the whole burst is delivered, so every trigger overlaps the first in-flight request. The button is disabled while a refresh runs, so later clicks are dropped by the UI itself.',
  'updateScope loads two more group pages first, so the scope is measured at the 40-group window cap.',
  'dom.localRunButtons counts the buttons of the local runs section: live local runs that are not a row of the current board window.',
  'The cold penalty is added to the first tracked request after page load; see firstScreen.firstRequest.',
];

type StepResult<T> = { ok: true; value: T } | { ok: false; error: string };
async function runStep<T>(name: string, body: () => Promise<T>, reset = true): Promise<StepResult<T>> {
  if (reset) metrics.reset();
  metrics.step = name;
  try { return { ok: true, value: await body() }; } catch (error) { return { ok: false, error: describe(error) }; } finally { metrics.step = ''; }
}

async function run(): Promise<PerfReport> {
  if (running) throw new Error('__gbPerf.run() is already running');
  running = true;
  const failures: PerfReport['failures'] = [];
  const steps: Record<string, unknown> = {};
  const startedAt = now();
  const environment = {
    userAgent: navigator.userAgent, language, documentLanguage: document.documentElement.lang,
    visibilityState: document.visibilityState, timeOrigin: round(performance.timeOrigin),
    viewport: { width: innerWidth, height: innerHeight }, devicePixelRatio,
  };
  try {
    await waitFor(() => !!byId('remote-board-toolbar'), 5_000, 'remote board');
    // The board registers its update subscription right after mounting.
    await waitFor(() => listeners.size > 0, 3_000, 'board update subscription');
    // The first-screen counters belong to page load, so that step keeps them.
    const first = await runStep('firstScreen', firstScreenStep, false);
    if (first.ok) steps.firstScreen = first.value;
    else { steps.firstScreen = { error: first.error }; failures.push({ step: 'firstScreen', error: first.error }); }
    const protocol: (readonly [string, () => Promise<unknown>])[] = [
      ['groupContinuation', groupContinuationStep], ['taskContinuation', taskContinuationStep], ['localPending', localPendingStep],
      ['options', optionsStep], ['typing', typingStep], ['filterSwitch', filterSwitchStep], ['refreshBurst', refreshBurstStep],
      ['refreshInFlight', refreshInFlightStep], ['hiddenPause', hiddenPauseStep], ['updateScope', updateScopeStep],
    ];
    for (const [name, body] of protocol) {
      // eslint-disable-next-line no-await-in-loop
      const result = await runStep(name, body);
      if (result.ok) steps[name] = result.value;
      else { steps[name] = { error: result.error }; failures.push({ step: name, error: result.error }); }
    }
  } catch (error) {
    failures.push({ step: 'run', error: describe(error) });
  } finally { running = false; metrics.step = ''; }
  // Also parked on the window, so a short eval can pick it up after a long run.
  window.__gbPerfLastReport = {
    version: 1, config: { ...config }, environment, dataset: dataset.stats, firstScreen: steps.firstScreen, steps,
    notes: NOTES, failures, startedAt: round(startedAt), finishedAt: round(now()),
  };
  return window.__gbPerfLastReport;
}

// ── RuntimeApi wrapper ──────────────────────────────────────────────────────
/** The live probe once perf mode is on; DemoApp reads it to wrap the page in a Profiler. */
export let perfProbe: PerfApi | null = null;

export function installPerfProbe(api: RuntimeApi, perf: PerfConfig): RuntimeApi {
  config = perf;
  dataset = createPerfDataset(perf.tasks, () => language);
  const synthetic: Partial<Record<PerfMethod, (args: unknown[]) => unknown>> = {
    getRemoteTaskBoard: args => dataset.board(args[0] as RemoteTaskBoardQuery),
    getRemoteTaskOptions: args => dataset.options(args[0] as RemoteTaskOptionsQuery),
    listLocalPendingSubmissions: args => dataset.pending(args[0] as LocalPendingQuery),
    getRemoteExecutionSummary: args => dataset.executionSummary(args[0] as string),
    getRemoteExecutionHistory: args => dataset.executionHistory(args[0] as string),
  };
  const base = (name: PerfMethod, args: unknown[]) => (api[name] as unknown as (...values: unknown[]) => unknown).apply(api, args);
  // Simulated server time; the cold penalty lands on the very first request.
  const instrument = (name: PerfMethod) => (...args: unknown[]) => {
    const cold = !coldUsed;
    coldUsed = true;
    const latencyMs = perf.latencyMs + (cold ? perf.coldMs : 0);
    const call = metrics.begin(name, `${name}|${canonicalJson(args)}`, latencyMs, cold);
    return (async () => {
      try {
        await sleep(latencyMs);
        while (gate) await gate;
        const read = synthetic[name];
        const response = name === 'previewRemoteQueuedTask'
          ? dataset.preview(args[0] as RemoteQueueLocator) ?? await base(name, args)
          : read ? read(args) : await base(name, args);
        metrics.end(call, responseBytes(response), null);
        return response;
      } catch (error) {
        metrics.end(call, responseBytes(error), error);
        throw error;
      }
    })();
  };
  const cache = new Map<string, unknown>();
  const wrapped: RuntimeApi = new Proxy(api, {
    get(target, property) {
      if (property === 'then' || typeof property !== 'string') return undefined;
      if (!cache.has(property)) {
        if ((PERF_METHODS as readonly string[]).includes(property)) cache.set(property, instrument(property as PerfMethod));
        else if (property === 'subscribeRemoteTaskUpdates') {
          cache.set(property, (listener: Listener) => {
            listeners.add(listener);
            return Promise.resolve(() => listeners.delete(listener));
          });
        } else if (property === 'getAppBootstrap') {
          cache.set(property, async () => {
            const next = await target.getAppBootstrap();
            language = next.preferences.language;
            return next;
          });
        } else if (property === 'saveDesktopPreferences') {
          cache.set(property, async (...args: Parameters<RuntimeApi['saveDesktopPreferences']>) => {
            const next = await target.saveDesktopPreferences(...args);
            language = args[2];
            return next;
          });
        } else cache.set(property, target[property as keyof RuntimeApi]);
      }
      return cache.get(property);
    },
  });
  perfProbe = {
    config: perf, snapshot: () => metrics.snapshot(), reset: () => metrics.reset(), emitUpdate, run,
    setTaskStatus: (remoteTaskId, status) => dataset.setTaskStatus(remoteTaskId, status),
  };
  window.__gbPerf = perfProbe;
  armFirstScreen();
  return wrapped;
}
