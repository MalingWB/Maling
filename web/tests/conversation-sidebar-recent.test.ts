import { readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

import type { ConversationSidebarVm } from '@/types';

import {
  CONVERSATION_PINNED_TASK_PAGE_SIZE,
  CONVERSATION_SIDEBAR_RECENT_WINDOW,
  CONVERSATION_TASK_PAGE_SIZE,
  applyConversationRecentTaskPage,
  applyConversationTaskPage,
  applyConversationPinnedTaskPage,
  applyConversationSidebarBootstrap,
  beginConversationRecentTaskLoad,
  conversationSidebarBootstrapInvalidationKeys,
  createEmptyConversationSidebar,
  failConversationRecentTaskLoad,
} from '@/lib/conversation-sidebar-loading';
import { applyConversationTaskSnapshot } from '@/lib/conversation-task-state';
import { applyConversationSidebarRunLifecycle, applyConversationSidebarRunStateUpdate, applyConversationSidebarTaskActivity } from '@/lib/conversation-sidebar-activity';
import { removeConversationSidebarTask } from '@/lib/conversation-sidebar-loading';

function recentRow(overrides: Partial<Parameters<typeof applyConversationRecentTaskPage>[1]['tasks'][number]> = {}) {
  return {
    projectId: 'a', taskId: 'task-1', taskUuid: 'uuid-1', title: 'Task A', autoTitle: false,
    runMode: 'direct' as const, runs: [], runHistoryStatus: 'not-loaded' as const, pinned: false,
    workspaceName: 'Workspace A', ...overrides,
  };
}

function sidebarWithRecent(recentTasks: ReturnType<typeof recentRow>[]) {
  return {
    ...createEmptyConversationSidebar(),
    workspaces: [
      { projectId: 'a', name: 'Workspace A', workspacePath: '/a' },
      { projectId: 'b', name: 'Workspace B', workspacePath: '/b' },
    ],
    recentTasks,
    recentTaskPage: { status: 'ready' as const, nextCursor: null },
  };
}

describe('conversation sidebar recent tasks', () => {
  it.each([false, true])('distinguishes overlapping pages from a live pause and resume (live=%s)', live => {
    const run = { runId: 'r', status: 'running', startedAt: '80Z', updatedAt: '100Z', resumable: false };
    const row = recentRow({ latestRun: run, runs: [run], activity: { phase: 'runtime-active', stopping: false } });
    const baseline = { ...sidebarWithRecent([row]), tasksByWorkspace: { a: [row] }, pinnedTasks: [row],
      pinRefs: [{ projectId: 'a', taskId: row.taskId }] };
    const paused = { ...row, latestRun: { ...run, updatedAt: '110Z', status: 'paused' }, activity: null };
    const event = { projectId: 'a', taskId: row.taskId, taskUuid: row.taskUuid, runId: 'r',
      roundId: 'round', nodeId: 'node', attemptId: 'attempt' };
    const current = live ? applyConversationSidebarRunStateUpdate(
      applyConversationSidebarRunStateUpdate(baseline, { ...event, status: 'paused', eventKind: 'run-paused' }),
      { ...event, status: 'running', eventKind: 'node-started' })
      : applyConversationTaskPage(baseline, { projectId: 'a', tasks: [paused], errors: [] }, false, baseline);
    const fresh = { ...row, latestRun: { ...run, updatedAt: '120Z' } };
    const next = applyConversationRecentTaskPage(current, { tasks: [live ? paused : fresh], errors: [] }, false, baseline);
    for (const projection of [next.tasksByWorkspace.a[0], next.recentTasks[0], next.pinnedTasks[0]]) {
      expect(projection.latestRun).toMatchObject({ status: 'running', updatedAt: live ? '110Z' : '120Z' });
      expect(projection.runs[0].status).toBe('running');
      expect(projection.activity).toEqual(live ? null : row.activity);
    }
    const refresh = applyConversationRecentTaskPage(next, { tasks: [paused], errors: [] }, false, next);
    if (live) expect(refresh.recentTasks[0].latestRun?.status).toBe('paused');
  });
  it.each(['workspace', 'recent', 'pinned'] as const)('keeps the live pause when a delayed %s page has a later metadata timestamp', source => {
    const run = { runId: 'r', status: 'running', startedAt: '80Z', updatedAt: '100Z', resumable: false };
    const row = recentRow({ latestRun: run, activity: { phase: 'runtime-active', stopping: false } });
    const baseline = { ...sidebarWithRecent([row]), tasksByWorkspace: { a: [row] }, pinnedTasks: [row],
      pinRefs: [{ projectId: 'a', taskId: row.taskId }] };
    const paused = applyConversationSidebarRunStateUpdate(baseline, {
      projectId: 'a', taskId: row.taskId, taskUuid: row.taskUuid, runId: 'r', status: 'paused', eventKind: 'run-paused',
      roundId: 'round', nodeId: 'node', attemptId: 'attempt',
    });
    const page = { projectId: 'a', tasks: [{ ...row, latestRun: { ...run, updatedAt: '110Z', currentNode: 'test' } }], errors: [] };
    const next = source === 'workspace' ? applyConversationTaskPage(paused, page, false, baseline)
      : source === 'pinned' ? applyConversationPinnedTaskPage(paused, page, false, baseline)
        : applyConversationRecentTaskPage(paused, page, false, baseline);
    for (const projection of [next.tasksByWorkspace.a[0], next.recentTasks[0], next.pinnedTasks[0]]) {
      expect(projection.latestRun).toMatchObject({ status: 'paused', currentNode: 'test' });
      expect(projection.activity).toBeNull();
    }
    const done = { ...row, latestRun: { ...run, status: 'completed' }, activity: null };
    expect(applyConversationRecentTaskPage(next, { tasks: [done], errors: [] }, false, baseline).recentTasks[0].latestRun?.status)
      .toBe('completed');
  });
  it('keeps a live activity timestamp across a delayed page', () => {
    const row = recentRow({ lastActivityAt: '100Z' });
    const other = recentRow({ taskId: 'task-2', taskUuid: 'uuid-2', lastActivityAt: '120Z' });
    const baseline = { ...sidebarWithRecent([other, row]), pinnedTasks: [other, row], tasksByWorkspace: { a: [other, row] } };
    const active = applyConversationSidebarTaskActivity(baseline, 'a', row.taskId, { phase: 'accepted', stopping: false }, '130Z');
    expect(active.recentTasks[0].taskUuid).toBe(row.taskUuid);
    const next = applyConversationRecentTaskPage(active, { tasks: [other, row], errors: [] }, false, baseline);
    expect(next.recentTasks[0].taskUuid).toBe(row.taskUuid);
    expect(next.recentTasks[0].lastActivityAt).toBe('130Z');
    const pinned = applyConversationPinnedTaskPage(next, { tasks: [other, row], errors: [] }, false, baseline);
    expect(pinned.pinnedTasks.map(task => task.taskUuid)).toEqual([other.taskUuid, row.taskUuid]);
    expect(pinned.pinnedTasks[1].lastActivityAt).toBe('130Z');
    expect(pinned.tasksByWorkspace.a[0].taskUuid).toBe(row.taskUuid);
  });

  it('keeps a live resume when a delayed pause advances only node metadata', () => {
    const run = { runId: 'r', status: 'paused', startedAt: '80Z', updatedAt: '100Z', resumable: false };
    const row = recentRow({ latestRun: run, runs: [run] });
    const baseline = sidebarWithRecent([row]);
    const resumed = applyConversationSidebarRunStateUpdate(baseline, {
      projectId: 'a', taskId: row.taskId, taskUuid: row.taskUuid, runId: 'r', status: 'running', eventKind: 'node-started',
      roundId: 'round', nodeId: 'node', attemptId: 'attempt',
    });
    const page = { tasks: [{ ...row, latestRun: { ...run, updatedAt: '110Z', currentNode: 'test' } }], errors: [] };
    const next = applyConversationRecentTaskPage(resumed, page, false, baseline);
    expect(next.recentTasks[0].latestRun).toMatchObject({ status: 'running', currentNode: 'test' });
    expect(next.recentTasks[0].runs[0]).toMatchObject({ status: 'running', currentNode: 'test' });
  });

  it.each(['workspace', 'recent'] as const)('keeps a promoted row missing from the delayed first %s page', source => {
    const old = recentRow({ lastActivityAt: '100Z' });
    const first = recentRow({ taskId: 'task-2', taskUuid: 'uuid-2', lastActivityAt: '120Z' });
    const baseline = { ...sidebarWithRecent([first, old]), tasksByWorkspace: { a: [first, old] } };
    const active = applyConversationSidebarTaskActivity(baseline, 'a', old.taskId, { phase: 'accepted', stopping: false }, '130Z');
    const page = { projectId: 'a', tasks: [first], errors: [] };
    const next = source === 'workspace' ? applyConversationTaskPage(active, page, false, baseline)
      : applyConversationRecentTaskPage(active, page, false, baseline);
    expect(next.tasksByWorkspace.a.map(row => row.taskUuid)).toEqual([old.taskUuid, first.taskUuid]);
    expect(next.recentTasks.map(row => row.taskUuid)).toEqual([old.taskUuid, first.taskUuid]);
  });

  it.each([true, false])('reconciles parallel first pages by run progress (running first %s)', runningFirst => {
    const baseline = sidebarWithRecent([]);
    const run = { runId: 'r', status: 'running', startedAt: '2026-06-01T00:00:00Z', resumable: false, updatedAt: '2026-06-01T01:00:00Z' };
    const running = recentRow({ latestRun: run, activity: { phase: 'running', stopping: false } });
    const done = recentRow({ latestRun: { ...run, status: 'completed', updatedAt: '2026-06-01T01:00:01Z' }, activity: null });
    const first = applyConversationTaskPage(baseline, { projectId: 'a', tasks: [runningFirst ? running : done], errors: [] }, false, baseline);
    const next = applyConversationRecentTaskPage(first, { tasks: [runningFirst ? done : running], errors: [] }, false, baseline);
    for (const row of [next.tasksByWorkspace.a[0], next.recentTasks[0]]) {
      expect(row.latestRun?.status).toBe('completed');
      expect(row.activity).toBeNull();
    }
  });
  it('accepts a newer run across concurrent pages and ignores an older run updated later', () => {
    const baseline = sidebarWithRecent([]);
    const old = { runId: 'run-01', startedAt: '100Z', updatedAt: '400Z', status: 'completed', resumable: false };
    const current = { ...old, runId: 'run-02', startedAt: '1970-01-01T00:03:20Z', updatedAt: '200Z', status: 'running' };
    for (const [first, second] of [[old, current], [current, old]]) {
      const workspace = applyConversationTaskPage(baseline, {
        projectId: 'a', tasks: [recentRow({ latestRun: first })], errors: [],
      }, false, baseline);
      const next = applyConversationRecentTaskPage(workspace, {
        tasks: [recentRow({ latestRun: second })], errors: [],
      }, false, baseline);
      expect(next.tasksByWorkspace.a[0].latestRun).toEqual(current);
      expect(next.recentTasks[0].latestRun).toEqual(current);
    }
  });

  it('keeps live activity changes when a delayed page carries newer run metadata', () => {
    const run = { runId: 'r', status: 'running', startedAt: '100Z', updatedAt: '100Z', resumable: false };
    const row = recentRow({ latestRun: run, activity: { phase: 'running', stopping: false } });
    const baseline = { ...sidebarWithRecent([row]), tasksByWorkspace: { a: [row] } };
    const settled = applyConversationSidebarTaskActivity(baseline, 'a', row.taskId, null);
    const snapshot = { ...row, latestRun: { ...run, updatedAt: '110Z', currentNode: 'testing' } };
    const next = applyConversationRecentTaskPage(settled, { tasks: [snapshot], errors: [] }, false, baseline);
    for (const projection of [next.tasksByWorkspace.a[0], next.recentTasks[0]]) {
      expect(projection.activity).toBeNull();
      expect(projection.latestRun?.currentNode).toBe('testing');
    }
  });

  it('drops the running-summary fallback when its own run pauses', () => {
    const row = recentRow({ activity: { phase: 'runtime-active', stopping: false },
      latestRun: { runId: 'run-1', status: 'running', outcome: null } as never });
    const event = { projectId: 'a', taskId: 'task-1', taskUuid: 'uuid-1', runId: 'run-1', status: 'paused' };
    const sidebar = sidebarWithRecent([row]);
    expect(applyConversationSidebarRunStateUpdate(sidebar, { ...event, runId: 'other' } as never)).toBe(sidebar);
    expect(applyConversationSidebarRunStateUpdate(sidebar, { ...event, taskUuid: 'old-task' } as never)).toBe(sidebar);
    expect(applyConversationSidebarRunStateUpdate(sidebar, event as never).recentTasks[0].activity).toBeNull();
    for (const phase of ['background', 'accepted']) {
      const active = recentRow({ ...row, activity: { phase, stopping: false } });
      expect(applyConversationSidebarRunStateUpdate(sidebarWithRecent([active]), event as never).recentTasks[0].activity).toBe(active.activity);
    }
  });
  it('shares fresh recent runtime facts only with matching task instances, retaining list-local data', () => {
    const running = recentRow({ activity: { phase: 'running', stopping: false } });
    const foreign = { ...running, projectId: 'b' };
    const reused = { ...running, taskUuid: 'old-uuid' };
    const sidebar = { ...sidebarWithRecent([running]), tasksByWorkspace: { a: [running, reused], b: [foreign] },
      pinnedTasks: [{ ...running, pinned: true, pinnedOrder: 2 }], pinRefs: [{ projectId: 'a', taskId: 'task-1' }] };
    const updated = applyConversationRecentTaskPage(sidebar, { tasks: [{ ...running, activity: null }], errors: [] }, false);
    expect(updated.tasksByWorkspace.a[0].activity).toBeNull();
    expect(updated.tasksByWorkspace.a[1]).toBe(reused);
    expect(updated.tasksByWorkspace.b).toBe(sidebar.tasksByWorkspace.b);
    expect(updated.pinnedTasks[0]).toMatchObject({ activity: null, pinned: true, pinnedOrder: 2 });
  });
  it.each(['workspace', 'recent', 'pinned'] as const)('a late %s page cannot restart activity cleared during the request', source => {
    const running = recentRow({ activity: { phase: 'running', stopping: false } });
    const baseline = { ...sidebarWithRecent([running]), tasksByWorkspace: { a: [running] }, pinnedTasks: [running],
      pinRefs: [{ projectId: 'a', taskId: running.taskId }] };
    const settled = applyConversationSidebarTaskActivity(baseline, 'a', running.taskId, null);
    const page = { projectId: 'a', tasks: [structuredClone(running)], errors: [] };
    const next = source === 'workspace' ? applyConversationTaskPage(settled, page, false, baseline)
      : source === 'pinned' ? applyConversationPinnedTaskPage(settled, page, false, baseline)
        : applyConversationRecentTaskPage(settled, page, false, baseline);
    expect([next.tasksByWorkspace.a[0], next.recentTasks[0], next.pinnedTasks[0]].map(row => row.activity)).toEqual([null, null, null]);
  });
  it.each(['workspace', 'recent', 'pinned'] as const)('preserves idle after a complete turn during a %s request', source => {
    const idle = recentRow({ activity: null, latestRun: { runId: 'r', status: 'running', startedAt: '80Z', updatedAt: '100Z', resumable: false } });
    const baseline = { ...sidebarWithRecent([idle]), tasksByWorkspace: { a: [idle] }, pinnedTasks: [idle],
      pinRefs: [{ projectId: 'a', taskId: idle.taskId }] };
    const activity = { phase: 'running', stopping: false };
    const running = applyConversationSidebarTaskActivity(baseline, 'a', idle.taskId, activity);
    const settled = applyConversationSidebarTaskActivity(running, 'a', idle.taskId, null);
    const page = { projectId: 'a', tasks: [{ ...idle, activity }], errors: [] };
    const next = source === 'workspace' ? applyConversationTaskPage(settled, page, true, baseline)
      : source === 'pinned' ? applyConversationPinnedTaskPage(settled, page, true, baseline)
        : applyConversationRecentTaskPage(settled, page, true, baseline);
    expect([next.tasksByWorkspace.a[0], next.recentTasks[0], next.pinnedTasks[0]].map(row => row.activity)).toEqual([null, null, null]);
    const fresh = applyConversationRecentTaskPage(next, page, false, next);
    expect(fresh.recentTasks[0].activity).toEqual(activity);
  });
  it('keeps intervening activity through task snapshots and resets it for a new task instance', () => {
    const idle = recentRow({ activity: null, pinned: true });
    const baseline = { ...sidebarWithRecent([idle]), tasksByWorkspace: { a: [idle] }, pinnedTasks: [idle] };
    const busy = { ...idle, activity: { phase: 'running', stopping: false } };
    const running = applyConversationSidebarTaskActivity(baseline, 'a', idle.taskId, busy.activity);
    const settled = applyConversationSidebarTaskActivity(running, 'a', idle.taskId, null);
    const refreshed = applyConversationTaskSnapshot(settled, { ...idle, title: 'renamed' });
    const next = applyConversationRecentTaskPage(refreshed, { tasks: [busy], errors: [] }, false, baseline);
    for (const row of [next.tasksByWorkspace.a[0], next.recentTasks[0], next.pinnedTasks[0]]) {
      expect(row.activity).toBeNull();
    }
    const recreated = applyConversationTaskSnapshot(next, { ...idle, taskUuid: 'different' });
    expect(recreated.recentTasks[0].activityRevision).toBeUndefined();
  });
  it('accepts a settled page after an overlapping read refreshed identical runtime facts', () => {
    const running = recentRow({ activity: { phase: 'accepted', stopping: false } });
    const baseline = { ...sidebarWithRecent([running]), tasksByWorkspace: { a: [running] } };
    const refreshed = applyConversationTaskPage(baseline, { projectId: 'a', tasks: [structuredClone(running)], errors: [] }, false);
    const next = applyConversationRecentTaskPage(refreshed, { tasks: [{ ...running, activity: null }], errors: [] }, false, baseline);
    expect([next.tasksByWorkspace.a[0].activity, next.recentTasks[0].activity]).toEqual([null, null]);
  });
  it('pages the merged list with cursor pagination and a bounded window', () => {
    let sidebar = createEmptyConversationSidebar();
    sidebar = beginConversationRecentTaskLoad(sidebar);
    expect(sidebar.recentTaskPage.status).toBe('loading');

    const first = Array.from({ length: 10 }, (_, index) => recentRow({ taskId: `task-${index}`, taskUuid: `uuid-${index}` }));
    sidebar = applyConversationRecentTaskPage(sidebar, { tasks: first, nextCursor: 'cursor-1', errors: [] }, false);
    expect(sidebar.recentTasks).toHaveLength(10);
    expect(sidebar.recentTaskPage).toEqual({ status: 'ready', nextCursor: 'cursor-1' });

    // Append dedupes by stable task identity and keeps the window bound.
    const appended = [first[0], ...Array.from({ length: 10 }, (_, index) => recentRow({ projectId: 'b', taskId: `task-b-${index}`, taskUuid: `uuid-b-${index}`, workspaceName: 'Workspace B' }))];
    const full = Array.from({ length: CONVERSATION_SIDEBAR_RECENT_WINDOW - 19 }, (_, index) => recentRow({ taskId: `task-fill-${index}`, taskUuid: `uuid-fill-${index}` }));
    sidebar = applyConversationRecentTaskPage(sidebar, { tasks: [...appended, ...full], nextCursor: 'more', errors: [] }, true);
    expect(sidebar.recentTasks).toHaveLength(CONVERSATION_SIDEBAR_RECENT_WINDOW);
    expect(new Set(sidebar.recentTasks.map((task) => task.taskUuid)).size).toBe(CONVERSATION_SIDEBAR_RECENT_WINDOW);
    expect(sidebar.recentTaskPage.nextCursor).toBeNull();

    sidebar = failConversationRecentTaskLoad(sidebar);
    expect(sidebar.recentTaskPage.status).toBe('error');
  });

  it('refreshes without duplicating rows and keeps loaded history like the workspace pages', () => {
    const first = [recentRow({ taskId: 'task-1', taskUuid: 'uuid-1' }), recentRow({ taskId: 'task-2', taskUuid: 'uuid-2' })];
    let sidebar = applyConversationRecentTaskPage(createEmptyConversationSidebar(), { tasks: first, nextCursor: null, errors: [] }, false);
    // A refresh (append=false) puts the incoming page first and keeps rows from
    // earlier pages that the fresh page no longer covers — same contract as
    // applyConversationTaskPage, so a refresh never clears loaded history.
    sidebar = applyConversationRecentTaskPage(sidebar, { tasks: [recentRow({ taskId: 'task-1', taskUuid: 'uuid-1' })], nextCursor: null, errors: [] }, false);
    expect(sidebar.recentTasks.map((task) => task.taskUuid)).toEqual(['uuid-1', 'uuid-2']);
    expect(sidebar.recentTasks).toHaveLength(2);
  });

  it('restarts the recent page when the workspace set changes', () => {
    let sidebar: ConversationSidebarVm = sidebarWithRecent([recentRow()]);
    sidebar = applyConversationSidebarBootstrap(sidebar, {
      workspaces: [{ projectId: 'b', name: 'Workspace B', workspacePath: '/b' }],
      pinRefs: [],
      lastActiveWorkspaceId: 'b',
      preferences: {},
    });
    expect(sidebar.recentTasks).toHaveLength(0);
    expect(sidebar.recentTaskPage).toEqual({ status: 'not-loaded', nextCursor: null });
  });

  it('projects activity updates into recent rows and moves advanced rows to the front', () => {
    const older = recentRow({ taskId: 'task-old', taskUuid: 'uuid-old', lastActivityAt: '2026-01-01T00:00:00Z' });
    const newer = recentRow({ projectId: 'b', taskId: 'task-new', taskUuid: 'uuid-new', workspaceName: 'Workspace B', lastActivityAt: '2026-06-01T00:00:00Z' });
    const sidebar = sidebarWithRecent([newer, older]);

    const updated = applyConversationSidebarTaskActivity(sidebar, 'a', 'task-old', { phase: 'prompt', stopping: false }, '2026-07-01T00:00:00Z');
    expect(updated.recentTasks[0].taskId).toBe('task-old');
    expect(updated.recentTasks[0].lastActivityAt).toBe('2026-07-01T00:00:00Z');
    expect(updated.recentTasks[0].workspaceName).toBe('Workspace A');
  });

  it('projects run-state updates into recent rows without reordering', () => {
    const row = recentRow({ runMode: 'workflow', taskId: 'task-1', latestRun: { runId: 'run-1', status: 'running', updatedAt: '2026-01-01T00:00:00Z' } as never });
    const sidebar = sidebarWithRecent([row]);
    const updated = applyConversationSidebarRunStateUpdate(sidebar, {
      projectId: 'a', taskId: 'task-1', taskUuid: 'uuid-1', runId: 'run-1', status: 'completed', outcome: 'success',
    } as never);
    expect(updated.recentTasks[0].latestRun?.status).toBe('completed');
    expect(updated.recentTasks[0].workspaceName).toBe('Workspace A');
  });

  it('settles a stale live-activity sample when the run reaches a terminal status', () => {
    // The last session update raced the runner: the row still pins a running
    // activity sample while the run has already completed. The terminal run
    // state must stop the spinner in the same projection.
    const row = recentRow({
      runMode: 'workflow',
      taskId: 'task-1',
      latestRun: { runId: 'run-1', status: 'running', updatedAt: '2026-01-01T00:00:00Z' } as never,
      activity: { phase: 'running', stopping: false },
    });
    const sidebar = sidebarWithRecent([row]);
    const updated = applyConversationSidebarRunStateUpdate(sidebar, {
      projectId: 'a', taskId: 'task-1', taskUuid: 'uuid-1', runId: 'run-1', status: 'completed', outcome: 'success',
    } as never);
    expect(updated.recentTasks[0].latestRun?.status).toBe('completed');
    expect(updated.recentTasks[0].activity ?? null).toBeNull();
  });

  it('keeps background facts alive across a terminal run state', () => {
    const row = recentRow({
      runMode: 'workflow',
      taskId: 'task-1',
      latestRun: { runId: 'run-1', status: 'running', updatedAt: '2026-01-01T00:00:00Z' } as never,
      activity: { phase: 'background', stopping: false },
    });
    const sidebar = sidebarWithRecent([row]);
    const updated = applyConversationSidebarRunStateUpdate(sidebar, {
      projectId: 'a', taskId: 'task-1', taskUuid: 'uuid-1', runId: 'run-1', status: 'completed', outcome: 'success',
    } as never);
    expect(updated.recentTasks[0].activity?.phase).toBe('background');
  });

  it('projects an active run lifecycle into recent rows of unloaded workspaces', () => {
    // The task lives only in the cross-workspace recent list: its workspace page
    // is not loaded, so the lifecycle event is the only projection available.
    const row = recentRow({
      runMode: 'workflow',
      taskId: 'task-1',
      latestRun: { runId: 'run-1', status: 'queued', outcome: null, updatedAt: '2026-01-01T00:00:00Z', resumable: true } as never,
      runs: [{ runId: 'run-1', status: 'queued', outcome: null, updatedAt: '2026-01-01T00:00:00Z', resumable: true } as never],
    });
    const sidebar = sidebarWithRecent([row]);
    const updated = applyConversationSidebarRunLifecycle(sidebar, 'a', 'task-1', 'run-1', {
      runtime: { active: true, phase: 'runtime-active' },
      acp: { liveTurnActivity: 'idle', stopping: false },
    } as never);
    expect(updated.recentTasks[0].latestRun?.status).toBe('running');
    expect(updated.recentTasks[0].latestRun?.resumable).toBe(false);
    expect(updated.recentTasks[0].workspaceName).toBe('Workspace A');
  });

  it('upserts task snapshots into recent rows and adds new tasks to the front', () => {
    const existing = recentRow({ taskId: 'task-1', lastActivityAt: '2026-01-01T00:00:00Z' });
    let sidebar = sidebarWithRecent([existing]);

    // Existing row is updated in place, keeping the workspace label.
    const updated = applyConversationTaskSnapshot(sidebar, { ...existing, title: 'Renamed', workspaceName: undefined } as never);
    expect(updated.recentTasks).toHaveLength(1);
    expect(updated.recentTasks[0].title).toBe('Renamed');
    expect(updated.recentTasks[0].workspaceName).toBe('Workspace A');

    // A brand-new task joins the merged front with its workspace name resolved.
    const created = applyConversationTaskSnapshot(updated, {
      projectId: 'b', taskId: 'task-9', taskUuid: 'uuid-9', title: 'New B', autoTitle: true, runMode: 'direct',
      runs: [], runHistoryStatus: 'not-loaded', pinned: false,
    } as never);
    expect(created.recentTasks[0].taskId).toBe('task-9');
    expect(created.recentTasks[0].workspaceName).toBe('Workspace B');
  });

  it('keeps recent row identity when a snapshot carries no visible change', () => {
    const existing = recentRow({ taskId: 'task-1', taskUuid: 'uuid-1', lastActivityAt: '2026-01-01T00:00:00Z' });
    const sidebar = sidebarWithRecent([existing]);

    // Identical authoritative snapshots arrive as fresh objects on every task
    // refresh; the memoized RecentTaskRow must not re-render for them.
    const unchanged = applyConversationTaskSnapshot(sidebar, { ...existing, workspaceName: undefined } as never);
    expect(unchanged.recentTasks).toBe(sidebar.recentTasks);

    // A visible change still rebuilds the row in place.
    const changed = applyConversationTaskSnapshot(sidebar, { ...existing, title: 'Renamed', workspaceName: undefined } as never);
    expect(changed.recentTasks).not.toBe(sidebar.recentTasks);
    expect(changed.recentTasks[0].title).toBe('Renamed');
  });

  it('inserts the very first conversation into a loaded-but-empty recent page', () => {
    const empty = sidebarWithRecent([]);
    expect(empty.recentTaskPage.status).toBe('ready');
    const created = applyConversationTaskSnapshot(empty, {
      projectId: 'a', taskId: 'task-1', taskUuid: 'uuid-1', title: 'First', autoTitle: true, runMode: 'direct',
      runs: [], runHistoryStatus: 'not-loaded', pinned: false,
    } as never);
    expect(created.recentTasks).toHaveLength(1);
    expect(created.recentTasks[0].taskId).toBe('task-1');
    expect(created.recentTasks[0].workspaceName).toBe('Workspace A');
  });

  it('drops a deleted task from the recent projection', () => {
    const sidebar = sidebarWithRecent([
      recentRow({ taskId: 'task-1', taskUuid: 'uuid-1' }),
      recentRow({ projectId: 'b', taskId: 'task-2', taskUuid: 'uuid-2', workspaceName: 'Workspace B' }),
    ]);
    const stale = removeConversationSidebarTask(sidebar, 'a', 'task-1', 'old-generation');
    expect(stale.recentTasks).toEqual(sidebar.recentTasks);
    const next = removeConversationSidebarTask(sidebar, 'a', 'task-1', 'uuid-1');
    expect(next.recentTasks.map((task) => task.taskId)).toEqual(['task-2']);
  });

  it('invalidates every page flight when the bootstrap identity set lands', () => {
    // Workspaces known only to the old sidebar state, only to the incoming
    // bootstrap, and to both — every page flight paginates a workspace set
    // that just changed, so all of their premises are void.
    let sidebar = sidebarWithRecent([recentRow()]);
    sidebar = {
      ...sidebar,
      tasksByWorkspace: { ...sidebar.tasksByWorkspace, 'gone-ws': [], 'kept-ws': [] },
    };
    const keys = conversationSidebarBootstrapInvalidationKeys(sidebar, {
      workspaces: [
        { projectId: 'kept-ws', name: 'Kept', workspacePath: '/kept' },
        { projectId: 'new-ws', name: 'New', workspacePath: '/new' },
      ],
      pinRefs: [],
      lastActiveWorkspaceId: 'new-ws',
      preferences: {},
    });
    expect(new Set(keys)).toEqual(new Set([
      'workspace:gone-ws',
      'workspace:kept-ws',
      'workspace:new-ws',
      'workspace:a',
      'workspace:b',
      'pinned',
      'recent',
    ]));
  });

  it('keeps every sidebar section at the documented 7-row page size', () => {
    expect(CONVERSATION_TASK_PAGE_SIZE).toBe(7);
    expect(CONVERSATION_PINNED_TASK_PAGE_SIZE).toBe(7);
    const app = readFileSync(path.resolve(__dirname, '../src/App.tsx'), 'utf8');
    expect(app).toContain('getConversationPinnedTaskPage(cursor, CONVERSATION_PINNED_TASK_PAGE_SIZE)');
    expect(app).toContain('getConversationTaskPage(projectId, cursor, CONVERSATION_TASK_PAGE_SIZE)');
    // The backend fallbacks must not disagree with the documented defaults.
    const viewModels = readFileSync(path.resolve(__dirname, '../../src-tauri/src/view_models_conversation.rs'), 'utf8');
    expect(viewModels).toContain('pub const CONVERSATION_RUN_PAGE_DEFAULT_LIMIT: usize = 7;');
    expect(viewModels).toContain('pub const CONVERSATION_PINNED_TASK_PAGE_DEFAULT_LIMIT: usize = 7;');
  });
});
