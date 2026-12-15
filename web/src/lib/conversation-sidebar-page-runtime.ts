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

/** Page membership, ordering and history belong to each list. Activity and latest run do not. */
export function reconcileSidebarPageRuntime(
  current: ConversationSidebarVm, next: ConversationSidebarVm, incoming: ConversationTaskRowVm[], atRequest?: ConversationSidebarVm,
): ConversationSidebarVm {
  const byProject = new Map<string, Map<string, ConversationTaskRowVm>>();
  for (const row of incoming) {
    if (!row.taskUuid) continue;
    let facts = row;
    if (atRequest && atRequest !== current) {
      const now = findConversationTask(current, row.projectId, row.taskId, row.taskUuid);
      const before = findConversationTask(atRequest, row.projectId, row.taskId, row.taskUuid);
      // An immutable projection changed while this read was in flight. Preserve
      // the intervening runtime facts instead of using response arrival order.
      if (now && (!before || !dequal(now.activity ?? null, before.activity ?? null)
        || !dequal(now.latestRun ?? null, before.latestRun ?? null))) facts = now;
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
    if (sameRun && dequal(row.activity ?? null, facts.activity ?? null)) return row;
    const latest = facts.latestRun;
    return { ...row, latestRun: latest, activity: facts.activity,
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
