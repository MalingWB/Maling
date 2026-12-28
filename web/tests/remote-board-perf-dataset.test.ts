import { describe, expect, it } from 'vitest';
import { PERF_PAGE_SIZE, canonicalJson, createPerfDataset, perfConfigFromHash, type PerfDataset } from '../../marketing/demo/perfBoard';
import type {
  DesktopLanguage, LocalPendingCategory, LocalPendingQuery, RemoteTaskBoardQuery, RemoteTaskGroupVm,
} from '../src/types';

const scope = { workspaceId: 'demo-team', bindingGeneration: 0 };
const boardScope = { ...scope, registrationId: 'demo-registration', runtimeId: 'demo-runtime' };
const query = (extra: Partial<RemoteTaskBoardQuery> = {}): RemoteTaskBoardQuery =>
  ({ ...scope, filter: 'all', projectId: null, search: '', cursor: null, issueId: null, ...extra });
const pendingQuery = (category: LocalPendingCategory, cursor: string | null): LocalPendingQuery => ({ ...scope, registrationId: 'demo-registration', category, cursor });

/** The thrown error of a failing read. */
function failure(read: () => unknown): Record<string, unknown> {
  try { read(); } catch (error) { return error as Record<string, unknown>; }
  throw new Error('expected the read to fail');
}

/** Every group page and, inside each group, every task page, exactly as the board reads them. */
function walkAll(data: PerfDataset, base: RemoteTaskBoardQuery) {
  const groups: RemoteTaskGroupVm[] = [];
  const tasks = new Map<string, string>();
  const sizes = new Map<string, number>();
  let cursor: string | null = null;
  for (;;) {
    const page = data.board({ ...base, cursor, ...(cursor ? { registrationId: boardScope.registrationId } : {}) });
    expect(page).toMatchObject(boardScope);
    expect(page.groups.length).toBeLessThanOrEqual(PERF_PAGE_SIZE.groups);
    for (const group of page.groups) {
      groups.push(group);
      sizes.set(group.issueId, 0);
      let current = group;
      for (;;) {
        expect(current.tasks.length).toBeLessThanOrEqual(PERF_PAGE_SIZE.tasks);
        for (const task of current.tasks) {
          expect(tasks.has(task.remoteTaskId)).toBe(false);
          tasks.set(task.remoteTaskId, task.status);
          sizes.set(group.issueId, sizes.get(group.issueId)! + 1);
        }
        if (!current.nextCursor) break;
        const deeper = data.board({ ...base, issueId: group.issueId, cursor: current.nextCursor, registrationId: page.registrationId });
        expect(deeper.groups).toHaveLength(1);
        expect(deeper.nextCursor).toBeNull();
        expect(deeper.groups[0]).toMatchObject({ issueId: group.issueId });
        expect(deeper.groups[0].nextCursor).not.toBe(current.nextCursor);
        current = deeper.groups[0];
      }
    }
    if (!page.nextCursor) return { groups, tasks, sizes };
    cursor = page.nextCursor;
  }
}

describe('remote board perf dataset', () => {
  const data = createPerfDataset(5000, () => 'zh-cn' as DesktopLanguage);
  const bigIssueId = data.stats.bigIssueId!;

  it('turns on only for a positive perf size and reads the simulated latency', () => {
    for (const hash of ['#remote-tasks', '#remote-tasks?perf=', '#remote-tasks?perf=abc', '#remote-tasks?perf=0', '#remote-tasks?perf=-5']) {
      expect(perfConfigFromHash(hash)).toBeNull();
    }
    expect(perfConfigFromHash('#remote-tasks?perf=5000&latency=30&cold=200')).toEqual({ tasks: 5000, latencyMs: 30, coldMs: 200 });
    expect(perfConfigFromHash('#remote-tasks?perf=5000')).toEqual({ tasks: 5000, latencyMs: 0, coldMs: 0 });
  });

  it('holds exactly 5000 tasks in pages of 20 groups and 20 tasks, read without gaps or repeats', () => {
    const { tasks, sizes } = walkAll(data, query());
    expect(tasks.size).toBe(5000);
    expect([...tasks.keys()]).toEqual([...tasks.keys()].sort((a, b) => Number(a.slice(10)) - Number(b.slice(10))));
    expect(new Set(tasks.values())).toEqual(new Set([
      'queued', 'dispatched', 'running', 'waiting_local_directory', 'deferred', 'completed', 'failed', 'cancelled',
    ]));
    expect(data.stats).toMatchObject({ tasks: 5000, issues: 241, projects: 60, bigIssueId: 'perf-issue-21' });
    const counts = [...sizes.values()];
    expect(counts.filter(size => size === 60)).toHaveLength(1);
    expect(counts.filter(size => size === 25)).toHaveLength(30);
    expect(counts.filter(size => size !== 60 && size !== 25).every(size => size <= 20)).toBe(true);
    const first = data.board(query());
    expect(first.groups).toHaveLength(20);
    expect(first.groups.every(group => group.tasks.length === 20 && group.nextCursor === null)).toBe(true);
    expect(first.nextCursor).toBeTruthy();
  });

  it('spreads the 60 queued tasks of the big issue over three task pages', () => {
    const all = walkAll(data, query());
    const first = data.board(query());
    const second = data.board(query({ cursor: first.nextCursor, registrationId: first.registrationId }));
    const ids: string[] = [];
    let page = second.groups.find(group => group.issueId === bigIssueId)!;
    for (let continuation = 0; continuation < 3; continuation++) {
      ids.push(...page.tasks.map(task => task.remoteTaskId));
      expect(page.tasks.every(task => task.status === 'queued')).toBe(true);
      if (page.nextCursor) page = data.board(query({ issueId: bigIssueId, cursor: page.nextCursor, registrationId: first.registrationId })).groups[0];
    }
    expect(page.nextCursor).toBeNull();
    expect(ids).toHaveLength(60);
    expect(new Set(ids).size).toBe(60);
    expect(new Set(ids.map(id => all.tasks.get(id)))).toEqual(new Set(['queued']));
  });

  it('rejects malformed, tampered and foreign cursors', () => {
    const first = data.board(query());
    const second = data.board(query({ cursor: first.nextCursor, registrationId: first.registrationId }));
    const taskCursor = second.groups.find(group => group.issueId === bigIssueId)!.nextCursor!;
    const groupCursor = JSON.parse(first.nextCursor!.slice('perf-c1:'.length)) as Record<string, unknown>;
    const invalidCursor = { code: 'demo.invalid-cursor' };
    const read = (cursor: string, extra: Partial<RemoteTaskBoardQuery> = {}) =>
      failure(() => data.board(query({ ...extra, cursor, registrationId: first.registrationId })));
    for (const cursor of [
      'nonsense', 'perf-c1:', 'perf-c1:[]', 'perf-c1:{"k":"g","r":"demo-registration","o":-1}', 'perf-c1:{"k":"p","r":"demo-registration","o":20}',
      taskCursor, `perf-c1:${JSON.stringify({ ...groupCursor, o: 7 })}`, `perf-c1:${JSON.stringify({ ...groupCursor, o: 20_000 })}`,
      `perf-c1:${JSON.stringify({ ...groupCursor, r: 'another-registration' })}`,
    ]) expect(read(cursor)).toMatchObject(invalidCursor);
    // A cursor is bound to the filter, project, plan and search it was issued for.
    const foreign: Partial<RemoteTaskBoardQuery>[] = [{ filter: 'queued' }, { projectId: 'perf-project-1' }, { search: 'GB-1' }, { issueId: bigIssueId }];
    for (const extra of foreign) expect(read(first.nextCursor!, extra)).toMatchObject(invalidCursor);
    const scoped = query({ projectId: 'perf-project-21' });
    const planBound = data.board(scoped).groups.find(group => group.issueId === bigIssueId)!.nextCursor!;
    expect(data.board({ ...scoped, registrationId: 'demo-registration', issueId: bigIssueId, cursor: planBound }).groups).toHaveLength(1);
    expect(read(planBound, { projectId: 'perf-project-21', planId: null, issueId: bigIssueId })).toMatchObject(invalidCursor);
    // Like the daemon: a continuation must carry the registration, a plan filter needs a project.
    expect(failure(() => data.board(query({ issueId: bigIssueId, cursor: taskCursor })))).toMatchObject({ code: 'demo.resource-not-found' });
    expect(failure(() => data.board(query({ cursor: first.nextCursor, registrationId: 'stale-registration' })))).toMatchObject({ code: 'demo.resource-not-found' });
    // The registration is checked first, as for any continuation; with it present
    // the malformed shape itself is an invalid query.
    expect(failure(() => data.board(query({ issueId: bigIssueId })))).toMatchObject({ code: 'demo.resource-not-found' });
    expect(failure(() => data.board(query({ issueId: bigIssueId, registrationId: 'demo-registration' })))).toMatchObject({ code: 'demo.invalid-query' });
    expect(failure(() => data.board(query({ planId: null })))).toMatchObject({ code: 'demo.invalid-query' });
    expect(failure(() => data.board(query({ workspaceId: 'other-team' })))).toMatchObject({ code: 'demo.resource-not-found' });
  });

  it('filters by status, project and plan, and searches issue keys and titles', () => {
    const all = walkAll(data, query());
    const buckets: Record<'queued' | 'running' | 'finished', readonly string[]> = {
      queued: ['queued', 'dispatched', 'running', 'waiting_local_directory'],
      running: ['dispatched', 'running', 'waiting_local_directory'], finished: ['completed', 'failed', 'cancelled'],
    };
    for (const filter of ['queued', 'running', 'finished'] as const) {
      const walked = walkAll(data, query({ filter }));
      expect(walked.tasks.size).toBe([...all.tasks.values()].filter(status => buckets[filter].includes(status)).length);
      for (const [id, status] of walked.tasks) expect([status, all.tasks.get(id)]).toEqual([status, status]);
    }
    const projectId = data.stats.bigProjectId;
    const plans = data.options({ ...scope, projectId, cursor: null });
    const byProject = walkAll(data, query({ projectId }));
    expect(byProject.groups).toHaveLength(5);
    expect(new Set(byProject.groups.map(group => group.projectName))).toEqual(new Set([data.projectName(projectId)]));
    expect(new Set(walkAll(data, query({ projectId, planId: plans.items[1].id })).groups.map(group => group.planName)))
      .toEqual(new Set([plans.items[1].name]));
    expect(walkAll(data, query({ projectId, planId: plans.items[0].id })).groups).toHaveLength(0);
    // Project 5 has no release plans, so every issue of it is unscheduled.
    const unscheduled = walkAll(data, query({ projectId: 'perf-project-5', planId: null }));
    expect(unscheduled.groups).toHaveLength(4);
    expect(unscheduled.groups.every(group => group.planName === null)).toBe(true);
    expect(walkAll(data, query({ search: ' gb-100 ' })).groups.map(group => group.issueKey))
      .toEqual(['GB-1001', 'GB-1002', 'GB-1003', 'GB-1004', 'GB-1005', 'GB-1006', 'GB-1007', 'GB-1008', 'GB-1009']);
    const words = all.groups[0].issueTitle.slice(4, 10);
    const byTitle = walkAll(data, query({ search: words }));
    expect(byTitle.groups.length).toBeGreaterThan(0);
    expect(byTitle.groups.every(group => group.issueTitle.includes(words))).toBe(true);
    expect(data.board(query({ search: 'no-such-requirement' }))).toMatchObject({ groups: [], nextCursor: null });
  });

  it('serves unpaginated projects, paged release plans and paged local pending with bound cursors', () => {
    const projectId = data.stats.bigProjectId;
    const projects = data.options({ ...scope, projectId: null, cursor: null });
    expect(projects.items).toHaveLength(60);
    expect(projects).toMatchObject({ nextCursor: null, projectId: null });
    const plans = [data.options({ ...scope, projectId, cursor: null })];
    plans.push(data.options({ ...scope, projectId, cursor: plans[0].nextCursor, registrationId: 'demo-registration' }));
    expect(plans.map(page => page.items.length)).toEqual([50, 10]);
    expect(plans[1].nextCursor).toBeNull();
    expect(new Set(plans.flatMap(page => page.items.map(item => item.id))).size).toBe(60);
    expect(failure(() => data.options({ ...scope, projectId: null, cursor: plans[0].nextCursor }))).toMatchObject({ code: 'demo.resource-not-found' });
    expect(failure(() => data.options({ ...scope, projectId: null, cursor: plans[0].nextCursor, registrationId: 'demo-registration' }))).toMatchObject({ code: 'demo.invalid-cursor' });
    expect(failure(() => data.options({ ...scope, projectId: 'perf-project-2', cursor: plans[0].nextCursor, registrationId: 'demo-registration' }))).toMatchObject({ code: 'demo.invalid-cursor' });
    expect(failure(() => data.options({ ...scope, projectId, cursor: plans[0].nextCursor, registrationId: 'stale' }))).toMatchObject({ code: 'demo.resource-not-found' });
    const expected = { attention: [50, 50, 20], draft: [50, 30] } as const;
    for (const category of ['attention', 'draft'] as const) {
      const pages = [data.pending(pendingQuery(category, null))];
      while (pages.at(-1)!.nextCursor) pages.push(data.pending(pendingQuery(category, pages.at(-1)!.nextCursor)));
      expect(pages.map(page => page.items.length)).toEqual(expected[category]);
      expect(pages.every(page => page.category === category && page.items.length <= PERF_PAGE_SIZE.pending)).toBe(true);
      expect(new Set(pages.flatMap(page => page.items.map(item => item.remoteTaskId))).size).toBe(expected[category].reduce((sum, size) => sum + size, 0));
    }
    const [first, draft] = [data.pending(pendingQuery('attention', null)), data.pending(pendingQuery('draft', null))];
    expect(first.items[0]).toMatchObject({ kind: 'submission', remoteTaskId: 'perf-task-1', revision: 1, state: 'unknown', step: 'upload',
      resubmittable: false, detail: { code: 'delivery.upload_unknown', field: 'report' } });
    expect(first.items[0]).not.toHaveProperty('operationId');
    expect(first.items[0]).toMatchObject({ canAcknowledge: true });
    expect(first.items[1]).toMatchObject({ state: 'failed', resubmittable: false, canAcknowledge: false, detail: { code: 'delivery.upload_rejected' } });
    expect(draft.items[0]).toMatchObject({ state: 'none', resubmittable: true, canAcknowledge: false });
    expect(failure(() => data.pending(pendingQuery('attention', draft.nextCursor!)))).toMatchObject({ code: 'demo.invalid-cursor' });
    expect(failure(() => data.pending({ ...pendingQuery('attention', null), registrationId: 'stale' }))).toMatchObject({ code: 'demo.resource-not-found' });
  });

  it('previews only queued tasks and reports the synthetic local runs', () => {
    // Issues 1-20 hold tasks 1-400; perf-task-401 is the first queued task of the big issue.
    const preview = data.preview({ ...boardScope, remoteTaskId: 'perf-task-401' });
    expect(preview).toMatchObject({ ...boardScope, remoteTaskId: 'perf-task-401', execution: 'gateway' });
    expect(preview!.content).toContain('补充回归用例');
    expect(data.preview({ ...boardScope, remoteTaskId: 'perf-task-1' })).toBeNull();
    expect(data.preview({ ...boardScope, remoteTaskId: 'demo-refund-api' })).toBeNull();
    const summary = data.executionSummary('demo-team');
    expect(summary.tasks).toHaveLength(12);
    expect(summary.tasks[0]).toMatchObject({ id: 'perf-task-201', workspaceId: 'demo-team', localTaskId: 'perf-local-task-1', runId: 'perf-run-1' });
    expect(data.executionHistory('demo-team').tasks).toHaveLength(50);
    expect(data.executionSummary('another-team')).toMatchObject({ syncComplete: false, tasks: [] });
    expect(canonicalJson([{ b: 1, a: [2, { d: 3, c: 4 }] }])).toBe('[{"a":[2,{"c":4,"d":3}],"b":1}]');
  });
});
