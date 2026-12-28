import { getRemoteTaskBoard } from '@/api';
import type {
  RemoteBoardTaskVm, RemoteTaskBoardPageVm, RemoteTaskBoardQuery, RemoteTaskGroupVm,
} from '@/types';
import { checkBoardScope } from './remoteTaskReads';

const PAGE_SIZE = 20;
const WINDOW_SIZE = PAGE_SIZE * 2;
export type BoardWindow = RemoteTaskBoardPageVm & { continued: boolean };

function append<T>(previous: T[], next: T[], id: (item: T) => string) {
  const items = new Map(previous.map(item => [id(item), item]));
  for (const item of next) items.set(id(item), item);
  return [...items.values()].slice(-WINDOW_SIZE);
}

function mergeGroup(group: RemoteTaskGroupVm, next: RemoteTaskGroupVm) {
  return { ...next, tasks: append(group.tasks, next.tasks, task => task.remoteTaskId) };
}

// Listing every field is required: a field missing here would stop updating a row or header.
const TASK_FIELDS = {
  remoteTaskId: true, nodeName: true, round: true, agentName: true, status: true, isNodeTask: true,
  autoExecute: true, needsAttention: true, taskTitle: true, localDeliveryRevision: true,
} as const satisfies Record<keyof Omit<RemoteBoardTaskVm, 'localRun'>, true>;

function sameRun(a: RemoteBoardTaskVm['localRun'], b: RemoteBoardTaskVm['localRun']) {
  return a === b || (!!a && !!b && a.projectId === b.projectId && a.taskId === b.taskId
    && a.taskUuid === b.taskUuid && a.runId === b.runId);
}

const GROUP_FIELDS = {
  issueId: true, issueKey: true, issueTitle: true, issueStatus: true, issueStatusName: true,
  projectId: true, autoExecutable: true, projectName: true, planName: true,
} as const satisfies Record<keyof Omit<RemoteTaskGroupVm, 'tasks' | 'nextCursor'>, true>;
const TASK_KEYS = Object.keys(TASK_FIELDS) as (keyof typeof TASK_FIELDS)[];
const GROUP_KEYS = Object.keys(GROUP_FIELDS) as (keyof RemoteTaskGroupVm)[];

/** Keep the object of every row and group the server reports unchanged, so a
 * memoized row or header does not render again after a background refresh.
 * With `order`, the rows of a group the user already continued keep their
 * positions, only known rows take the server's new value, and the group keeps
 * the cursor its continuation started from. */
function reconcile(previous: RemoteTaskGroupVm | undefined, next: RemoteTaskGroupVm, order?: RemoteBoardTaskVm[]) {
  const before = new Map(previous?.tasks.map(task => [task.remoteTaskId, task]));
  const fresh = new Map(next.tasks.map(task => [task.remoteTaskId, task]));
  const source = order ? order.map(task => fresh.get(task.remoteTaskId) ?? task) : next.tasks;
  const tasks = source.map(task => {
    const kept = before.get(task.remoteTaskId);
    return kept && sameRun(kept.localRun, task.localRun) && TASK_KEYS.every(field => kept[field] === task[field]) ? kept : task;
  });
  if (!previous) return { ...next, tasks };
  // Membership, order, header or cursor: any difference yields a new group.
  const sameRows = tasks.length === previous.tasks.length && tasks.every((task, index) => task === previous.tasks[index]);
  const sameCursor = order !== undefined || next.nextCursor === previous.nextCursor;
  if (sameRows && sameCursor && GROUP_KEYS.every(field => previous[field] === next[field])) return previous;
  return { ...next, tasks, nextCursor: order ? previous.nextCursor : next.nextCursor };
}

/** Background events must not reset an explicitly continued window. Update
 * known rows in place, retaining the original reference-time cursor chain.
 * An explicit refresh starts a new chain from the beginning. */
function refreshWindow(previous: BoardWindow, page: BoardWindow): BoardWindow {
  const fresh = new Map(page.groups.map(group => [group.issueId, group]));
  let changed = false;
  const groups = previous.groups.map(group => {
    const update = fresh.get(group.issueId);
    if (!update) return group;
    const merged = reconcile(group, update, group.tasks);
    changed ||= merged !== group;
    return merged;
  });
  return changed || previous.execution !== page.execution ? { ...previous, groups, execution: page.execution } : previous;
}

/** A background refresh of the first page follows the server's order and
 * membership, but rows and groups it reports identically keep their objects. */
function refreshFirstPage(previous: BoardWindow, page: BoardWindow): BoardWindow {
  const before = new Map(previous.groups.map(group => [group.issueId, group]));
  const groups = page.groups.map(group => reconcile(before.get(group.issueId), group));
  const unchanged = groups.length === previous.groups.length && groups.every((group, index) => group === previous.groups[index]);
  return unchanged && page.nextCursor === previous.nextCursor && page.execution === previous.execution ? previous : { ...page, groups };
}

export async function readBoardPage(query: RemoteTaskBoardQuery): Promise<BoardWindow> {
  const page = await getRemoteTaskBoard(query);
  checkBoardScope(query, page);
  if (!page.runtimeId?.trim() || !page.registrationId?.trim() || page.groups.length > PAGE_SIZE
    || page.groups.some(group => !group.issueId?.trim() || group.tasks.length > PAGE_SIZE)) {
    throw new Error('Invalid task page');
  }
  return { ...page, continued: false };
}

// Only the transport page is shared across identical in-flight queries. Merge
// against the window of the current intent, never a previous tab's window.
export function mergeBoardPage(query: RemoteTaskBoardQuery, page: BoardWindow, previous?: BoardWindow): BoardWindow {
  const sameRegistration = previous && previous.runtimeId === page.runtimeId && previous.registrationId === page.registrationId;
  if (query.cursor === null) {
    if (!sameRegistration) return page;
    return previous.continued ? refreshWindow(previous, page) : refreshFirstPage(previous, page);
  }
  if (!sameRegistration) throw { code: 'multica.runtime-offline' };
  if (query.issueId !== null) {
    const [next] = page.groups;
    if (page.groups.length !== 1 || next.issueId !== query.issueId || next.nextCursor === query.cursor) {
      throw new Error('Invalid task continuation');
    }
    const groups = previous.groups.map(group => group.issueId === query.issueId ? mergeGroup(group, next) : group);
    return { ...previous, groups, continued: true };
  }
  if (page.nextCursor === query.cursor) throw new Error('Invalid group continuation');
  const groups = append(previous.groups, page.groups, group => group.issueId);
  return { ...page, groups, continued: true };
}
