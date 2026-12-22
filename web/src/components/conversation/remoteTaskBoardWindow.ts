import { getRemoteTaskBoard } from '@/api';
import type { RemoteTaskBoardPageVm, RemoteTaskBoardQuery, RemoteTaskGroupVm } from '@/types';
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

/** Background events must not reset an explicitly continued window. Update
 * known rows in place, retaining the original reference-time cursor chain.
 * An explicit refresh starts a new chain from the beginning. */
function refreshWindow(previous: BoardWindow, page: RemoteTaskBoardPageVm): BoardWindow {
  const fresh = new Map(page.groups.map(group => [group.issueId, group]));
  const groups = previous.groups.map(group => {
    const update = fresh.get(group.issueId);
    if (!update) return group;
    const rows = new Map(update.tasks.map(task => [task.remoteTaskId, task]));
    return { ...update, tasks: group.tasks.map(task => rows.get(task.remoteTaskId) ?? task), nextCursor: group.nextCursor };
  });
  return { ...previous, groups };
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
    if (sameRegistration && previous.continued) return refreshWindow(previous, page);
    return page;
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
