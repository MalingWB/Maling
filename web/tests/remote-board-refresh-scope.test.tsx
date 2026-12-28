/** @vitest-environment jsdom */
import { act, StrictMode, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
// The fixture registers the API mock; import it before anything that reads it.
import {
  byId, countRenders, localTask, page as fixturePage, reads, renderPage, respond, scope, submission, unmountPage,
} from './remote-task-board-fixture';
import { mergeBoardPage } from '@/components/conversation/remoteTaskBoardWindow';
import { TooltipProvider } from '@/components/ui/tooltip';
import { RemoteTaskManagementPage } from '@/pages/RemoteTaskManagementPage';
import type { RemoteBoardFilter, RemoteTaskBoardPageVm, RemoteTaskGroupVm, RemoteTaskVm } from '@/types';

const task = (remoteTaskId: string, status = 'queued') => ({
  remoteTaskId, autoExecute: null, nodeName: `Node ${remoteTaskId}`, round: 1, agentName: 'Agent', status,
});
const group = (issueId: string, tasks: RemoteTaskGroupVm['tasks'], nextCursor: string | null = null): RemoteTaskGroupVm => ({
  projectId: 'cloud:project', autoExecutable: false, issueId, issueKey: `GB-${issueId}`, issueTitle: `Title ${issueId}`, issueStatus: 'in_progress',
  projectName: 'Project', planName: null, tasks, nextCursor,
});
const firstPage = (): RemoteTaskBoardPageVm => ({
  ...scope, runtimeId: 'runtime-a', registrationId: 'reg-a', nextCursor: null,
  groups: [group('one', [task('t-1'), task('t-2')]), group('two', [task('t-3')])],
});
const query = (filter: RemoteBoardFilter = 'all') => ({
  ...scope, filter, projectId: null, search: '', cursor: null as string | null, issueId: null as string | null,
});

const settle = () => new Promise<void>(resolve => { setTimeout(resolve, 60); });
async function backgroundUpdate() {
  const before = reads.getRemoteTaskBoard.mock.calls.length;
  await act(async () => { reads.subscribeRemoteTaskUpdates.mock.calls.at(-1)![0](); await settle(); });
  expect(reads.getRemoteTaskBoard.mock.calls.length).toBe(before + 1);
}

/** Every read answers with new objects, as the IPC boundary does. */
const freshBoard = () => structuredClone(fixturePage);
const runFor = (remoteTaskId: string): RemoteTaskVm => ({ ...structuredClone(localTask), id: remoteTaskId });
function summaryWith(runs: RemoteTaskVm[]) {
  return async (workspaceId: string) => ({ ...scope, workspaceId, syncComplete: true, tasks: runs.map(run => structuredClone(run)) });
}

describe('remote board window keeps row identity across background refreshes', () => {
  it('reuses unchanged groups and rows and replaces only what the server changed', () => {
    const previous = mergeBoardPage(query(), { ...firstPage(), continued: false });
    expect(previous.continued).toBe(false);

    const same = mergeBoardPage(query(), { ...firstPage(), continued: false }, previous);
    expect(same).toBe(previous);

    const changed = firstPage();
    changed.groups = [group('one', [task('t-1'), task('t-2', 'running')]), group('two', [task('t-3')])];
    const next = mergeBoardPage(query(), { ...changed, continued: false }, previous);
    expect(next).not.toBe(previous);
    expect(next.groups[0]).not.toBe(previous.groups[0]);
    expect(next.groups[0].tasks[0]).toBe(previous.groups[0].tasks[0]);
    expect(next.groups[0].tasks[1]).not.toBe(previous.groups[0].tasks[1]);
    expect(next.groups[0].tasks[1].status).toBe('running');
    expect(next.groups[1]).toBe(previous.groups[1]);

    // A row that left the page drops out without disturbing the other group.
    const shrunk = firstPage();
    shrunk.groups = [group('one', [task('t-1')]), group('two', [task('t-3')])];
    const fewer = mergeBoardPage(query(), { ...shrunk, continued: false }, next);
    expect(fewer.groups[0]).not.toBe(next.groups[0]);
    expect(fewer.groups[0].tasks).toEqual([next.groups[0].tasks[0]]);
    expect(fewer.groups[1]).toBe(next.groups[1]);

    // A group that left the first page is gone and a new one keeps its place.
    const reordered = firstPage();
    reordered.groups = [group('new', [task('t-9')]), group('two', [task('t-3')])];
    const moved = mergeBoardPage(query(), { ...reordered, continued: false }, previous);
    expect(moved.groups.map(item => item.issueId)).toEqual(['new', 'two']);
    expect(moved.groups[1]).toBe(previous.groups[1]);
  });

  it('reconciles auto-run eligibility and intervention state even when server status stays unchanged', () => {
    const previous = { ...firstPage(), continued: false };
    const fresh = structuredClone(previous);
    fresh.groups[0].projectId = 'new-project';
    fresh.groups[0].autoExecutable = true;
    fresh.groups[0].tasks[0].autoExecute = true;
    fresh.groups[0].tasks[1].needsAttention = true;
    const next = mergeBoardPage(query(), fresh, previous);
    expect(next.groups[0]).toEqual(fresh.groups[0]);
    expect(next.groups[1]).toBe(previous.groups[1]);
  });

  it.each([false, true])('shares equal local locators but retires changed or removed locators (continued: %s)', continued => {
    const previous = { ...firstPage(), continued };
    const localRun = { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'r' };
    previous.groups[0].tasks[0].localRun = localRun;
    expect(mergeBoardPage(query(), structuredClone(previous), previous)).toBe(previous);
    for (const field of ['projectId', 'taskId', 'taskUuid', 'runId'] as const) {
      const changed = structuredClone(previous);
      changed.groups[0].tasks[0].localRun![field] = 'changed';
      const next = mergeBoardPage(query(), changed, previous);
      expect(next.groups[0].tasks[0].localRun?.[field]).toBe('changed');
      expect(next.groups[0].tasks[1]).toBe(previous.groups[0].tasks[1]);
    }
    const removed = mergeBoardPage(query(), { ...firstPage(), continued: false }, previous);
    expect(removed.groups[0].tasks[0].localRun).toBeUndefined();
    const renamed = structuredClone(previous);
    renamed.groups[0].tasks[0].taskTitle = 'New name';
    expect(mergeBoardPage(query(), renamed, previous).groups[0].tasks[0].taskTitle).toBe('New name');
    const replaced = { ...firstPage(), registrationId: 'replacement', continued: false };
    expect(mergeBoardPage(query(), replaced, previous)).toBe(replaced);
  });

  it('follows a new order the server reports inside a group', () => {
    const previous = mergeBoardPage(query(), { ...firstPage(), continued: false });
    const reordered = firstPage();
    reordered.groups = [group('one', [task('t-2'), task('t-1')]), group('two', [task('t-3')])];

    const next = mergeBoardPage(query(), { ...reordered, continued: false }, previous);
    expect(next.groups[0]).not.toBe(previous.groups[0]);
    expect(next.groups[0].tasks).toEqual([previous.groups[0].tasks[1], previous.groups[0].tasks[0]]);
    expect(next.groups[1]).toBe(previous.groups[1]);
  });

  it('does the same for a window the user continued', () => {
    const first = mergeBoardPage(query(), { ...firstPage(), continued: false });
    const nextQuery = { ...query(), cursor: 'groups-next' };
    const continuation = { ...firstPage(), nextCursor: null, groups: [group('three', [task('t-4')], 'tasks-next')] };
    const continued = mergeBoardPage(nextQuery, { ...continuation, continued: false }, first);
    expect(continued.continued).toBe(true);
    expect(continued.groups.map(item => item.issueId)).toEqual(['one', 'two', 'three']);

    const same = mergeBoardPage(query(), { ...firstPage(), continued: false }, continued);
    expect(same).toBe(continued);

    const changed = firstPage();
    changed.groups = [group('one', [task('t-1', 'completed'), task('t-2')]), group('two', [task('t-3')])];
    const next = mergeBoardPage(query(), { ...changed, continued: false }, continued);
    expect(next.groups[0]).not.toBe(continued.groups[0]);
    expect(next.groups[0].tasks[0].status).toBe('completed');
    expect(next.groups[0].tasks[1]).toBe(continued.groups[0].tasks[1]);
    expect(next.groups[1]).toBe(continued.groups[1]);
    expect(next.groups[2]).toBe(continued.groups[2]);
    expect(next.groups.map(item => item.issueId)).toEqual(['one', 'two', 'three']);

    // The reference-time cursor chain of a continued window is kept: a group
    // without a continuation when it was read does not grow one afterwards,
    // and the continued group keeps its own cursor.
    const withCursor = firstPage();
    withCursor.groups = [group('one', [task('t-1'), task('t-2')], 'tasks-new'), group('two', [task('t-3')])];
    const cursors = mergeBoardPage(query(), { ...withCursor, continued: false }, continued);
    expect(cursors.groups[0].nextCursor).toBeNull();
    expect(cursors.groups[2].nextCursor).toBe('tasks-next');
  });
});

describe('remote board re-renders only the rows a task update changed', () => {
  it('renders no task row, header or pending section for an update that returns identical data', async () => {
    const renders = countRenders();
    reads.listLocalPendingSubmissions.mockImplementation(async query => respond(query, query.category === 'attention' ? [submission('one')] : []));
    reads.getRemoteTaskBoard.mockImplementation(async () => freshBoard());
    reads.getRemoteExecutionSummary.mockImplementation(summaryWith([runFor('two')]));
    await renderPage();
    expect(byId('remote-task-one')).toBeTruthy();
    const mounted = { rows: renders.rows, headers: renders.headers, pending: renders.pending };
    expect(mounted.rows).toBeGreaterThan(0);
    expect(mounted.headers).toBeGreaterThan(0);
    expect(mounted.pending).toBeGreaterThan(0);

    await backgroundUpdate();
    expect(renders.rows).toBe(mounted.rows);
    expect(renders.headers).toBe(mounted.headers);
    expect(renders.pending).toBe(mounted.pending);
    await unmountPage();
  });

  it('renders exactly the changed row and its group header', async () => {
    const renders = countRenders();
    reads.listLocalPendingSubmissions.mockImplementation(async query => respond(query, query.category === 'attention' ? [submission('one')] : []));
    reads.getRemoteTaskBoard.mockImplementation(async () => freshBoard());
    reads.getRemoteExecutionSummary.mockImplementation(summaryWith([runFor('two')]));
    await renderPage();
    const mounted = { rows: renders.rows, headers: renders.headers, pending: renders.pending };
    expect(mounted.rows).toBeGreaterThan(0);

    const next = freshBoard();
    next.groups[0].tasks[1].status = 'running';
    reads.getRemoteTaskBoard.mockImplementation(async () => structuredClone(next));
    await backgroundUpdate();
    expect(renders.rows).toBe(mounted.rows + 1);
    expect(renders.headers).toBe(mounted.headers + 1);
    expect(renders.pending).toBe(mounted.pending);
    expect(byId('remote-task-two')?.textContent).toContain(i18n.t('remote.board.status.running'));
    expect(document.querySelector('[data-testid="remote-preview-two"]')).toBeNull();
    expect(byId('remote-preview-one')).toBeTruthy();
    await unmountPage();
  });

  it('renders no task row when the application re-renders the page with new callbacks', async () => {
    const renders = countRenders();
    reads.listLocalPendingSubmissions.mockImplementation(async query => respond(query, query.category === 'attention' ? [submission('one')] : []));
    const running = freshBoard();
    running.groups[0].tasks[1].status = 'running';
    reads.getRemoteTaskBoard.mockImplementation(async () => structuredClone(running));
    reads.getRemoteExecutionSummary.mockImplementation(summaryWith([runFor('two')]));
    const calls: unknown[][] = [];
    let rendersSoFar = 0;
    let redraw = () => {};
    function Application() {
      const [, setState] = useState(0);
      redraw = () => setState(value => value + 1);
      // The application creates this function on every render, as on a task
      // update; each one reports the render that created it.
      const render = ++rendersSoFar;
      return <TooltipProvider><RemoteTaskManagementPage onSelectRun={(...args) => { calls.push([render, ...args]); }} onExecuteTask={() => {}} /></TooltipProvider>;
    }
    const host = document.body.appendChild(document.createElement('div'));
    const root: Root = createRoot(host);
    try {
      await act(async () => { root.render(<StrictMode><Application /></StrictMode>); await settle(); });
      expect(byId('remote-open-two')).toBeTruthy();
      const mounted = { rows: renders.rows, headers: renders.headers, pending: renders.pending };
      expect(mounted.rows).toBeGreaterThan(0);
      expect(mounted.pending).toBeGreaterThan(0);

      await act(async () => { redraw(); await settle(); });
      await act(async () => { redraw(); await settle(); });
      expect(renders.rows).toBe(mounted.rows);
      expect(renders.headers).toBe(mounted.headers);
      expect(renders.pending).toBe(mounted.pending);

      // The row still reaches the handler of the latest application render.
      await act(async () => { byId('remote-open-two').click(); });
      expect(calls).toEqual([[rendersSoFar, 'local-project', 'local-task', 'run-a']]);
    } finally {
      await act(async () => { root.unmount(); });
      host.remove();
    }
  });
});
