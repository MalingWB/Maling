/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type {
  LocalPendingDraftQuery, LocalPendingDraftVm, LocalPendingItemVm, LocalPendingPageVm, LocalPendingQuery,
} from '@/types';
import {
  byId, click, group, options, page, press, reads, renderPage, scope, select,
} from './remote-task-board-fixture';

type OptionItem = { id: string; name: string };
type SubmissionItem = Extract<LocalPendingItemVm, { kind: 'submission' }>;

function optionItems(prefix: string, start: number, count: number): OptionItem[] {
  return Array.from({ length: count }, (_, index) => {
    const id = start + index;
    return { id: `${prefix}${id}`, name: `${prefix.toUpperCase()}${id}` };
  });
}

function submission(remoteTaskId: string, operationSuffix: string): LocalPendingItemVm {
  return {
    kind: 'submission', remoteTaskId,
    operationId: `10000000-0000-4000-8000-${operationSuffix.padStart(12, '0')}`,
    updatedAt: 1_757_379_600, revision: 2, mode: 'explicit', state: 'unknown', step: 'conclusion',
  };
}

function respondPending(query: LocalPendingQuery, items: LocalPendingItemVm[]): LocalPendingPageVm {
  return {
    workspaceId: query.workspaceId, bindingGeneration: query.bindingGeneration, runtimeId: page.runtimeId,
    registrationId: page.registrationId, category: query.category, items, nextCursor: null,
  };
}

function draftFor(query: LocalPendingDraftQuery): LocalPendingDraftVm {
  return {
    remoteTaskId: query.remoteTaskId,
    revision: query.revision,
    editGeneration: 0,
    manualOnly: false,
    operation: {
      operationId: query.operationId,
      revision: query.revision,
      mode: 'explicit',
      state: 'unknown',
      step: query.step,
    },
    conclusion: 'pass',
    fields: [],
    attachments: [],
    defects: [],
    bugIds: [],
    bugIdCount: 0,
  };
}

describe('remote board real fields', () => {
  it('renders a deferred task as a known status without a preparation action', async () => {
    const deferredTask = {
      remoteTaskId: 'deferred-one', nodeName: 'Retry payment', round: 0, agentName: 'Agent D', status: 'deferred',
    };
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [deferredTask] }] });
    await renderPage();
    const row = byId('remote-task-deferred-one');
    expect(row.textContent).toContain(i18n.t('remote.board.status.deferred'));
    expect(row.textContent).not.toContain(i18n.t('remote.board.status.unknown'));
    expect(row.querySelector('[data-testid^="remote-prepare-"]')).toBeNull();
    expect(document.querySelector('[data-testid^="remote-prepare-"]')).toBeNull();
  });

  it('hides round zero on task rows, pending labels and the draft identity while keeping positive rounds', async () => {
    const tasks = [
      { remoteTaskId: 'round-zero', nodeName: 'Zero node', round: 0, agentName: 'Agent Zero', status: 'running' },
      { remoteTaskId: 'round-two', nodeName: 'Second node', round: 2, agentName: 'Agent Two', status: 'running' },
    ];
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks }] });
    reads.listLocalPendingSubmissions.mockImplementation(async query => respondPending(query, [
      submission('round-zero', '1'), submission('round-two', '2'),
    ]));
    reads.getLocalPendingDraft.mockImplementation(async query => draftFor(query));
    await renderPage();

    const zeroRound = i18n.t('remote.queue.round', { round: 0 });
    const twoRound = i18n.t('remote.queue.round', { round: 2 });
    const zeroRow = byId('remote-task-round-zero');
    expect(zeroRow.textContent).not.toContain(zeroRound);
    expect(zeroRow.textContent).toContain('Zero node');
    const twoRow = byId('remote-task-round-two');
    expect(twoRow.textContent).toContain(twoRound);
    expect(twoRow.textContent).toContain('Second node');

    const zeroPending = byId('local-pending-item-round-zero');
    expect(zeroPending.textContent).not.toContain(zeroRound);
    expect(zeroPending.textContent).toContain(group.issueTitle);
    expect(zeroPending.textContent).toContain('Zero node');
    expect(byId('local-pending-item-round-two').textContent).toContain(twoRound);

    await click(byId('local-pending-view-round-zero'));
    await act(async () => {});
    const sheet = byId('local-pending-draft-sheet');
    expect(sheet.textContent).toContain(group.issueTitle);
    expect(sheet.textContent).toContain('Zero node');
    expect(sheet.textContent).not.toContain(zeroRound);
    await press(sheet, 'Escape');
    expect(document.querySelector('[data-testid="local-pending-draft-sheet"]')).toBeNull();

    await click(byId('local-pending-view-round-two'));
    await act(async () => {});
    expect(byId('local-pending-draft-sheet').textContent).toContain(twoRound);
  });

  it('hides round zero in the preparation sheet while keeping positive rounds', async () => {
    const tasks = [
      { remoteTaskId: 'prep-zero', nodeName: 'Zero node', round: 0, agentName: 'Agent Zero', status: 'queued' },
      { remoteTaskId: 'prep-two', nodeName: 'Two node', round: 2, agentName: 'Agent Two', status: 'queued' },
    ];
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks }] });
    reads.previewRemoteQueuedTask.mockImplementation(async locator => ({
      ...locator, goal: 'Goal', content: 'Body', materials: [], requirements: [], feedback: null, canExecute: false,
    }));
    await renderPage();
    await click(byId('remote-prepare-prep-zero'));
    await act(async () => {});
    const sheet = byId('remote-queue-sheet');
    expect(sheet.textContent).not.toContain(i18n.t('remote.queue.round', { round: 0 }));
    expect(sheet.textContent).toContain('Zero node');
    await press(sheet, 'Escape');
    expect(document.querySelector('[data-testid="remote-queue-sheet"]')).toBeNull();
    await click(byId('remote-prepare-prep-two'));
    await act(async () => {});
    expect(byId('remote-queue-sheet').textContent).toContain(i18n.t('remote.queue.round', { round: 2 }));
  });

  it('accepts a full project option list without pagination affordances', async () => {
    const projects = optionItems('p', 0, 60);
    reads.getRemoteTaskOptions.mockImplementation(async query => ({
      ...query, registrationId: page.registrationId, items: projects, nextCursor: null,
    }));
    const { host } = await renderPage();
    expect(reads.getRemoteTaskOptions).toHaveBeenCalledExactlyOnceWith({ ...scope, projectId: null, cursor: null });
    expect(host.textContent).not.toContain(i18n.t('remote.board.optionsFailed'));

    const labels = (await options('remote-board-project')).map(option => option.textContent);
    expect(labels).toContain(i18n.t('remote.board.allProjects'));
    for (const project of projects) expect(labels).toContain(project.name);
    expect(labels).toHaveLength(projects.length + 1);
    expect(labels).not.toContain(i18n.t('remote.board.moreOptions'));
    expect(labels).not.toContain(i18n.t('common.back'));
    expect(reads.getRemoteTaskOptions).toHaveBeenCalledTimes(1);
  });

  it.each<[string, OptionItem[], string | null]>([
    ['a non-null cursor', optionItems('p', 0, 1), 'next'],
    ['more than 500 items', optionItems('p', 0, 501), null],
  ])('shows the options failure state for %s on the full project read', async (_name, items, nextCursor) => {
    reads.getRemoteTaskOptions.mockImplementation(async query => ({
      ...query, registrationId: page.registrationId, items, nextCursor,
    }));
    const { host } = await renderPage();
    await act(async () => {});
    expect(host.textContent).toContain(i18n.t('remote.board.optionsFailed'));
    expect(byId('remote-board-project').matches(':disabled')).toBe(true);
  });

  it('keeps 50-item plan paging, the recent 100 window and more/back navigation', async () => {
    const projectId = 'p0';
    reads.getRemoteTaskOptions.mockImplementation(async query => {
      if (query.projectId === null) {
        return {
          ...query, registrationId: page.registrationId,
          items: [{ id: projectId, name: 'P0' }], nextCursor: null,
        };
      }
      const pageIndex = query.cursor === null ? 0 : Number(query.cursor.slice(1));
      return {
        workspaceId: query.workspaceId,
        bindingGeneration: query.bindingGeneration,
        registrationId: page.registrationId,
        projectId: query.projectId,
        items: optionItems('plan', pageIndex * 50, 50),
        nextCursor: pageIndex < 2 ? `c${pageIndex + 1}` : null,
      };
    });
    await renderPage();
    await select('remote-board-project', 'P0');
    await act(async () => {});
    expect(reads.getRemoteTaskOptions).toHaveBeenLastCalledWith({ ...scope, projectId, cursor: null });

    let pageOptions = await options('remote-board-plan');
    let labels = pageOptions.map(option => option.textContent);
    expect(labels.filter(label => label?.startsWith('PLAN'))).toHaveLength(50);
    expect(labels).toContain(i18n.t('remote.board.moreOptions'));
    expect(labels).not.toContain(i18n.t('common.back'));

    await click(pageOptions.find(option => option.textContent === i18n.t('remote.board.moreOptions'))!);
    await act(async () => {});
    expect(reads.getRemoteTaskOptions).toHaveBeenLastCalledWith({
      ...scope, projectId, cursor: 'c1', registrationId: page.registrationId,
    });
    pageOptions = await options('remote-board-plan');
    labels = pageOptions.map(option => option.textContent);
    expect(labels.filter(label => label?.startsWith('PLAN'))).toHaveLength(100);
    expect(labels).toContain(i18n.t('remote.board.moreOptions'));
    expect(labels).not.toContain(i18n.t('common.back'));

    await click(pageOptions.find(option => option.textContent === i18n.t('remote.board.moreOptions'))!);
    await act(async () => {});
    expect(reads.getRemoteTaskOptions).toHaveBeenLastCalledWith({
      ...scope, projectId, cursor: 'c2', registrationId: page.registrationId,
    });
    pageOptions = await options('remote-board-plan');
    labels = pageOptions.map(option => option.textContent);
    expect(labels.filter(label => label?.startsWith('PLAN'))).toHaveLength(100);
    expect(labels).toContain('PLAN50');
    expect(labels).toContain('PLAN149');
    expect(labels).not.toContain('PLAN49');
    expect(labels).not.toContain(i18n.t('remote.board.moreOptions'));
    expect(labels).toContain(i18n.t('common.back'));

    await click(pageOptions.find(option => option.textContent === i18n.t('common.back'))!);
    await act(async () => {});
    expect(reads.getRemoteTaskOptions).toHaveBeenLastCalledWith({ ...scope, projectId, cursor: null });
    labels = (await options('remote-board-plan')).map(option => option.textContent);
    expect(labels.filter(label => label?.startsWith('PLAN'))).toHaveLength(50);
    expect(labels).toContain('PLAN0');
    expect(labels).not.toContain('PLAN50');
    expect(labels).toContain(i18n.t('remote.board.moreOptions'));
    expect(labels).not.toContain(i18n.t('common.back'));
  });
});
