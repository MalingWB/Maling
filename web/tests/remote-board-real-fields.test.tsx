/** @vitest-environment jsdom */
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import { byId, click, contains, countRenders, draft, group, options, page, press, reads, renderPage, respond, scope, select, submission, typeInto } from './remote-task-board-fixture';

type OptionItem = { id: string; name: string };
const round = (value: number) => i18n.t('remote.queue.round', { round: value });

function optionItems(prefix: string, start: number, count: number): OptionItem[] {
  return Array.from({ length: count }, (_, index) => {
    const id = start + index;
    return { id: `${prefix}${id}`, name: `${prefix.toUpperCase()}${id}` };
  });
}

describe('remote board real fields', () => {
  it('renders a deferred task as a known status without a preview action', async () => {
    const deferredTask = {
      remoteTaskId: 'deferred-one', nodeName: 'Retry payment', round: 0, agentName: 'Agent D', status: 'deferred',
    };
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks: [deferredTask] }] });
    await renderPage();
    const row = byId('remote-task-deferred-one');
    expect(row.textContent).toContain(i18n.t('remote.board.status.deferred'));
    expect(row.textContent).not.toContain(i18n.t('remote.board.status.unknown'));
    expect(row.querySelector('[data-testid^="remote-preview-"]')).toBeNull();
    expect(document.querySelector('[data-testid^="remote-preview-"]')).toBeNull();
  });

  it('hides round zero on task rows, pending labels and the draft identity while keeping positive rounds', async () => {
    const tasks = [
      { remoteTaskId: 'round-zero', nodeName: 'Zero node', round: 0, agentName: 'Agent Zero', status: 'running' },
      { remoteTaskId: 'round-two', nodeName: 'Second node', round: 2, agentName: 'Agent Two', status: 'running' },
    ];
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks }] });
    reads.listLocalPendingSubmissions.mockImplementation(async query => respond(query, query.category === 'verify' ? [submission('round-zero'), submission('round-two')] : []));
    reads.reviewLocalDelivery.mockImplementation(async request => draft(request.locator.remoteTaskId, { writable: false }));
    await renderPage();
    const zeroRow = byId('remote-task-round-zero').textContent;
    expect(zeroRow).not.toContain(round(0));
    contains(zeroRow, ['Zero node']);
    contains(byId('remote-task-round-two').textContent, [round(2), 'Second node']);
    const zeroPending = byId('local-pending-item-round-zero').textContent;
    expect(zeroPending).not.toContain(round(0));
    expect(byId('remote-task-round-zero').contains(byId('local-pending-item-round-zero'))).toBe(true);
    expect(byId('remote-task-round-two').contains(byId('local-pending-item-round-two'))).toBe(true);
    expect(byId('remote-task-round-two').textContent?.split(round(2))).toHaveLength(2);

    await click(byId('local-pending-view-round-zero'));
    await act(async () => {});
    const sheet = byId('remote-delivery-sheet').textContent;
    expect(sheet).not.toContain(round(0));
    contains(sheet, [group.issueTitle, 'Zero node']);
    await press(byId('remote-delivery-sheet'), 'Escape');
    expect(document.querySelector('[data-testid="remote-delivery-sheet"]')).toBeNull();

    await click(byId('local-pending-view-round-two'));
    await act(async () => {});
    // The view reads through the page instance that listed the row, at the revision the row carries.
    expect(reads.reviewLocalDelivery).toHaveBeenLastCalledWith({ revision: 2,
      locator: { ...scope, runtimeId: page.runtimeId, registrationId: page.registrationId, remoteTaskId: 'round-two' } });
    contains(byId('remote-delivery-sheet').textContent, [round(2)]);
  });

  it('hides round zero in the preview sheet while keeping positive rounds', async () => {
    const tasks = [
      { remoteTaskId: 'prep-zero', nodeName: 'Zero node', round: 0, agentName: 'Agent Zero', status: 'queued' },
      { remoteTaskId: 'prep-two', nodeName: 'Two node', round: 2, agentName: 'Agent Two', status: 'queued' },
    ];
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, groups: [{ ...group, tasks }] });
    reads.previewRemoteQueuedTask.mockImplementation(async locator => ({
      ...locator, goal: 'Goal', content: 'Body', materials: [], outputFields: [], handoff: null, execution: 'gateway',
    }));
    await renderPage();
    await click(byId('remote-preview-prep-zero'));
    await act(async () => {});
    const sheet = byId('remote-queue-sheet');
    expect(sheet.textContent).not.toContain(round(0));
    expect(sheet.textContent).toContain('Zero node');
    await press(sheet, 'Escape');
    expect(document.querySelector('[data-testid="remote-queue-sheet"]')).toBeNull();
    await click(byId('remote-preview-prep-two'));
    await act(async () => {});
    expect(byId('remote-queue-sheet').textContent).toContain(round(2));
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
    // A window shows `planned` plan rows and offers either "more" or "back", never both.
    const read = async (cursor: string | null, planned: number, more: boolean) => {
      expect(reads.getRemoteTaskOptions).toHaveBeenLastCalledWith({
        ...scope, projectId, cursor, ...(cursor ? { registrationId: page.registrationId } : {}),
      });
      const shown = await options('remote-board-plan');
      const labels = shown.map(option => option.textContent);
      expect(labels.filter(label => label?.startsWith('PLAN'))).toHaveLength(planned);
      expect(labels).toContain(i18n.t(more ? 'remote.board.moreOptions' : 'common.back'));
      expect(labels).not.toContain(i18n.t(more ? 'common.back' : 'remote.board.moreOptions'));
      return { shown, labels };
    };
    let view = await read(null, 50, true);
    const step = async (key: 'remote.board.moreOptions' | 'common.back') => {
      await click(view.shown.find(option => option.textContent === i18n.t(key))!);
      await act(async () => {});
    };
    await step('remote.board.moreOptions');
    view = await read('c1', 100, true);
    await step('remote.board.moreOptions');
    view = await read('c2', 100, false);
    expect(view.labels).toContain('PLAN50');
    expect(view.labels).toContain('PLAN149');
    expect(view.labels).not.toContain('PLAN49');
    await step('common.back');
    view = await read(null, 50, true);
    expect(view.labels).toContain('PLAN0');
    expect(view.labels).not.toContain('PLAN50');
  });

  it('searches projects without reloading and keeps the list to a fixed height', async () => {
    const projects = optionItems('p', 0, 60);
    reads.getRemoteTaskOptions.mockImplementation(async query => ({
      ...query, registrationId: page.registrationId, items: projects, nextCursor: null,
    }));
    await renderPage();
    const shown = await options('remote-board-project');
    expect(shown).toHaveLength(61);
    expect(shown[0].closest('[data-slot="command-list"]')?.className).toContain('max-h-72');
    const renders = countRenders();
    await typeInto(document.querySelector<HTMLInputElement>('[data-slot="command-input"]')!, 'P5');
    await act(async () => {});
    // Typing belongs to the open list: no task row, group header or pending section renders again.
    expect(renders).toEqual({ rows: 0, headers: 0, pending: 0 });
    const labels = [...document.querySelectorAll<HTMLElement>('[role="option"]')].map(option => option.textContent);
    // Matches come first so Enter picks one; "all" stays reachable below them.
    expect(labels).toEqual(['P5', ...Array.from({ length: 10 }, (_, index) => `P${50 + index}`), i18n.t('remote.board.allProjects')]);
    expect(document.querySelector('[role="option"][aria-selected="true"]')?.textContent).toBe('P5');
    await click([...document.querySelectorAll<HTMLElement>('[role="option"]')].find(option => option.textContent === 'P53')!);
    expect(document.querySelector('[role="option"]')).toBeNull();
    // Searching issues no read; picking a project only starts the plan picker's first page.
    expect(reads.getRemoteTaskOptions).toHaveBeenCalledTimes(2);
    expect(reads.getRemoteTaskOptions).toHaveBeenLastCalledWith({ ...scope, projectId: 'p53', cursor: null });
    expect(byId('remote-board-project').textContent).toContain('P53');
    // The search is forgotten once the list closes.
    expect((await options('remote-board-project')).length).toBe(61);
  });

  it('searches the loaded release plans and keeps the navigation entries listed', async () => {
    const plans = [{ id: 'winter', name: 'Winter release' }, { id: 'spring', name: 'Spring release' }, { id: 'autumn', name: 'Autumn release' }];
    reads.getRemoteTaskOptions.mockImplementation(async query => (query.projectId === null
      ? { ...query, registrationId: page.registrationId, items: [{ id: 'p0', name: 'P0' }], nextCursor: null }
      : { workspaceId: query.workspaceId, bindingGeneration: query.bindingGeneration,
        registrationId: page.registrationId, projectId: query.projectId, items: plans, nextCursor: null }));
    await renderPage();
    await select('remote-board-project', 'P0');
    await act(async () => {});
    await options('remote-board-plan');
    await typeInto(document.querySelector<HTMLInputElement>('[data-slot="command-input"]')!, 'SPR');
    await act(async () => {});
    const labels = [...document.querySelectorAll<HTMLElement>('[role="option"]')].map(option => option.textContent);
    expect(labels).toEqual(['Spring release', i18n.t('remote.board.allPlans'), i18n.t('remote.board.unscheduled')]);
    await typeInto(document.querySelector<HTMLInputElement>('[data-slot="command-input"]')!, 'zzz');
    await act(async () => {});
    // A search that matches no plan still leaves the two navigation entries, in their usual order.
    expect([...document.querySelectorAll<HTMLElement>('[role="option"]')].map(option => option.textContent))
      .toEqual([i18n.t('remote.board.allPlans'), i18n.t('remote.board.unscheduled')]);
    expect(reads.getRemoteTaskOptions).toHaveBeenCalledTimes(2);
    await click([...document.querySelectorAll<HTMLElement>('[role="option"]')].find(option => option.textContent === i18n.t('remote.board.unscheduled'))!);
    expect(byId('remote-board-plan').textContent).toContain(i18n.t('remote.board.unscheduled'));
    expect(reads.getRemoteTaskBoard).toHaveBeenLastCalledWith(expect.objectContaining({ projectId: 'p0', planId: null }));
  });
});
