import { parseTimestamp } from '@/lib/datetime';
import { dequal } from 'dequal/lite';
import type { ConversationSidebarVm, ConversationTaskRowVm } from '@/types';

export function activityTime(row: ConversationTaskRowVm) {
  return parseTimestamp(row.lastActivityAt)?.getTime() ?? 0;
}

export function orderTaskRows<T extends ConversationTaskRowVm>(tasks: T[]) {
  return tasks.sort((left, right) => activityTime(right) - activityTime(left) || right.taskId.localeCompare(left.taskId));
}

export function findConversationTask(
  sidebar: ConversationSidebarVm, projectId: string, taskId: string, taskUuid?: string | null,
) {
  const matches = (row: ConversationTaskRowVm) => row.projectId === projectId && row.taskId === taskId
    && (!taskUuid || row.taskUuid === taskUuid);
  return sidebar.tasksByWorkspace[projectId]?.find(matches) ?? sidebar.pinnedTasks.find(matches)
    ?? sidebar.recentTasks?.find(matches) ?? null;
}

function mapChanged<T>(rows: T[], project: (row: T) => T): T[] {
  let next = rows;
  rows.forEach((row, i) => {
    const updated = project(row);
    if (updated === row) return;
    if (next === rows) next = rows.slice();
    next[i] = updated;
  });
  return next;
}

export function isTerminalConversationRunStatus(status: string) {
  return ['completed', 'failed', 'cancelled', 'killed'].includes(status.trim().toLowerCase());
}

/** A replacement row from IPC has no knowledge of intervening client-side activity. */
export function withActivityRevision(current: ConversationTaskRowVm, incoming: ConversationTaskRowVm) {
  if (current === incoming) return incoming;
  const revision = dequal(current.activity ?? null, incoming.activity ?? null)
    ? current.activityRevision
    : (current.activityRevision ?? 0) + 1;
  const liveRunRevision = current.latestRun?.runId === incoming.latestRun?.runId ? current.liveRunRevision : undefined;
  return revision === incoming.activityRevision && liveRunRevision === incoming.liveRunRevision
    ? incoming : { ...incoming, activityRevision: revision, liveRunRevision };
}

// Parallel pages can discover the same task before any list has a baseline.
// Only advance an intervening projection when the incoming run proves progress.
function advancesRun(current: ConversationTaskRowVm, incoming: ConversationTaskRowVm) {
  const a = current.latestRun;
  const b = incoming.latestRun;
  if (!a || !b) return Boolean(b);
  if (a.runId !== b.runId) {
    const start = parseTimestamp(a.startedAt);
    const nextStart = parseTimestamp(b.startedAt);
    return Boolean(start && nextStart && nextStart > start);
  }
  const terminal = isTerminalConversationRunStatus(a.status);
  if (terminal !== isTerminalConversationRunStatus(b.status)) return !terminal;
  const updated = parseTimestamp(a.updatedAt);
  const nextUpdated = parseTimestamp(b.updatedAt);
  return Boolean(updated && nextUpdated && nextUpdated > updated);
}

/** Membership, pin order and history belong to each list. Runtime facts are shared. */
export function reconcileSidebarPageRuntime(
  current: ConversationSidebarVm, next: ConversationSidebarVm, incoming: ConversationTaskRowVm[], atRequest?: ConversationSidebarVm,
): ConversationSidebarVm {
  const byProject = new Map<string, Map<string, ConversationTaskRowVm>>();
  for (const row of incoming) {
    if (!row.taskUuid) continue;
    let facts = row;
    const now = findConversationTask(current, row.projectId, row.taskId, row.taskUuid);
    if (now) {
      if (atRequest && atRequest !== current) {
        const before = findConversationTask(atRequest, row.projectId, row.taskId, row.taskUuid);
        const activityChanged = now.activityRevision !== before?.activityRevision
          || (before && !dequal(now.activity ?? null, before.activity ?? null));
        // A page discovering a new run resets its counter. Only live events
        // on that run can advance it, even if the old run had the same count.
        const baseline = now.latestRun?.runId === before?.latestRun?.runId ? before?.liveRunRevision : undefined;
        const liveRunChanged = now.liveRunRevision !== baseline;
        const runChanged = liveRunChanged || !before || !dequal(now.latestRun ?? null, before.latestRun ?? null);
        if ((runChanged || activityChanged) && !advancesRun(now, row)) {
          facts = now;
        } else if (liveRunChanged && now.latestRun && row.latestRun
          && row.latestRun.runId === now.latestRun.runId
          && !isTerminalConversationRunStatus(row.latestRun.status)) {
          // Live lifecycle events have no updatedAt. A page can advance node
          // metadata without proving it observed a pause/resume after the request.
          facts = { ...row, activity: now.activity, latestRun: {
            ...row.latestRun, status: now.latestRun.status, outcome: now.latestRun.outcome,
          } };
        } else if (activityChanged && now.latestRun?.runId === row.latestRun?.runId
          && now.latestRun?.status === row.latestRun?.status) {
          // A newer node or timestamp does not order independent live activity.
          facts = { ...row, activity: now.activity };
        }
      }
      if (now.lastActivityAt !== row.lastActivityAt) {
        const newest = activityTime(now) > activityTime(row) ? now : row;
        if (facts.lastActivityAt !== newest.lastActivityAt) facts = { ...facts, lastActivityAt: newest.lastActivityAt };
      }
      facts = withActivityRevision(now, facts);
    }
    let project = byProject.get(row.projectId);
    if (!project) byProject.set(row.projectId, project = new Map());
    project.set(row.taskUuid, facts);
  }
  if (!byProject.size) return next;
  function projectRows<T extends ConversationTaskRowVm>(rows: T[], pinned = false) {
    let reordered = false;
    const projected = mapChanged(rows, row => {
      const facts = row.taskUuid && byProject.get(row.projectId)?.get(row.taskUuid);
      if (!facts || facts === row || facts.taskId !== row.taskId) return row;
      const sameRun = dequal(row.latestRun ?? null, facts.latestRun ?? null);
      const advanceTime = facts.lastActivityAt !== row.lastActivityAt && activityTime(facts) > activityTime(row);
      if (!advanceTime && sameRun && row.liveRunRevision === facts.liveRunRevision
        && row.activityRevision === facts.activityRevision && dequal(row.activity ?? null, facts.activity ?? null)) return row;
      reordered ||= advanceTime;
      const latest = facts.latestRun;
      return { ...row, latestRun: latest, activity: facts.activity, activityRevision: facts.activityRevision, liveRunRevision: facts.liveRunRevision,
        ...(advanceTime ? { lastActivityAt: facts.lastActivityAt } : {}),
        runs: sameRun || !latest ? row.runs : mapChanged(row.runs, run => run.runId === latest.runId ? latest : run) };
    });
    // mapChanged copied this bounded window if a timestamp advanced.
    return reordered && !pinned ? orderTaskRows(projected) : projected;
  }
  let tasksByWorkspace = next.tasksByWorkspace;
  for (const projectId of byProject.keys()) {
    const rows = tasksByWorkspace[projectId];
    if (!rows) continue;
    const updated = projectRows(rows);
    if (updated !== rows) {
      if (tasksByWorkspace === next.tasksByWorkspace) tasksByWorkspace = { ...tasksByWorkspace };
      tasksByWorkspace[projectId] = updated;
    }
  }
  return { ...next, tasksByWorkspace, recentTasks: projectRows(next.recentTasks),
    pinnedTasks: projectRows(next.pinnedTasks, true) };
}
