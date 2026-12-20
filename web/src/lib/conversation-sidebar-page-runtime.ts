import { parseTimestamp } from '@/lib/datetime';
import { dequal } from 'dequal/lite';
import type { ConversationSidebarVm, ConversationTaskRowVm } from '@/types';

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
  return revision === incoming.activityRevision ? incoming : { ...incoming, activityRevision: revision };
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

/** Page membership, ordering and history belong to each list. Activity and latest run do not. */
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
        const runChanged = !before || !dequal(now.latestRun ?? null, before.latestRun ?? null);
        if ((runChanged || activityChanged) && !advancesRun(now, row)) {
          facts = now;
        } else if (activityChanged && now.latestRun?.runId === row.latestRun?.runId
          && now.latestRun?.status === row.latestRun?.status) {
          // A newer node or timestamp does not order independent live activity.
          facts = { ...row, activity: now.activity };
        }
      }
      facts = withActivityRevision(now, facts);
    }
    let project = byProject.get(row.projectId);
    if (!project) byProject.set(row.projectId, project = new Map());
    project.set(row.taskUuid, facts);
  }
  if (!byProject.size) return next;
  const projectRuntime = <T extends ConversationTaskRowVm>(row: T): T => {
    const facts = row.taskUuid && byProject.get(row.projectId)?.get(row.taskUuid);
    if (!facts || facts === row || facts.taskId !== row.taskId) return row;
    const sameRun = dequal(row.latestRun ?? null, facts.latestRun ?? null);
    if (sameRun && row.activityRevision === facts.activityRevision && dequal(row.activity ?? null, facts.activity ?? null)) return row;
    const latest = facts.latestRun;
    return { ...row, latestRun: latest, activity: facts.activity, activityRevision: facts.activityRevision,
      runs: sameRun || !latest ? row.runs : mapChanged(row.runs, run => run.runId === latest.runId ? latest : run) };
  };
  let tasksByWorkspace = next.tasksByWorkspace;
  for (const projectId of byProject.keys()) {
    const rows = tasksByWorkspace[projectId];
    if (!rows) continue;
    const updated = mapChanged(rows, projectRuntime);
    if (updated !== rows) {
      if (tasksByWorkspace === next.tasksByWorkspace) tasksByWorkspace = { ...tasksByWorkspace };
      tasksByWorkspace[projectId] = updated;
    }
  }
  return { ...next, tasksByWorkspace, recentTasks: mapChanged(next.recentTasks, projectRuntime),
    pinnedTasks: mapChanged(next.pinnedTasks, projectRuntime) };
}
