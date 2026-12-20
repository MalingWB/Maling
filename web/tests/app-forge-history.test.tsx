/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { AppProviders } from '@/components/AppProviders';
import { fileContentStore } from '@/components/workspace/files/file-content-store';
import i18n from '@/i18n';
import { mockErrorBlockedConversationRun } from '@/mockData';
import type { ConversationRunVm, ConversationTerminalResultVm } from '@/types';
import { forgeHistoryFixture } from './helpers/forge-history-fixture';

// Keep the real App/Shell/WorkspaceShell/sidebar/history page. Only unrelated heavy destinations and notifications are replaced.
vi.mock('@/pages/ConversationHomePage', () => ({ ConversationHomePage: () => null }));
vi.mock('@/pages/ConversationRunPage', () => ({ ConversationRunPage: () => <div data-run-page /> }));
vi.mock('@/components/acp/ACPChatDialog', () => ({ configureAcpResourceCacheSessionCount: vi.fn() }));
vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));
vi.mock('@/lib/use-intervention-notifications', () => ({ useInterventionNotifications: vi.fn() }));
vi.mock('@/lib/use-scheduled-notifications', () => ({ useScheduledNotifications: vi.fn() }));
vi.mock('@/components/scheduled-tasks/useScheduledRuntimeSettings', () => ({ prefetchScheduledRuntimeSettings: vi.fn() }));
vi.mock('@/components/settings/useImSettings', () => ({ prefetchImSettings: vi.fn() }));

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', vi.fn(() => ({ matches: false, addEventListener() {}, removeEventListener() {} })));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
});
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

async function mount(registered: boolean, fixture = forgeHistoryFixture(registered)) {
  for (const key of Object.keys(fixture) as (keyof typeof fixture)[]) vi.spyOn(browserApi, key).mockImplementation(fixture[key]);
  window.history.replaceState(null, '', '/chat');
  const host = document.createElement('div'); document.body.append(host);
  const root = createRoot(host);
  await act(async () => root.render(<AppProviders><App /></AppProviders>));
  return async () => { await act(async () => root.unmount()); host.remove(); };
}
function button(key: string, within: ParentNode = document) {
  const button = [...within.querySelectorAll('button')].find(el => el.textContent === i18n.t(key));
  expect(button, key).toBeDefined();
  return button!;
}
const fixedNavigation = () => document.querySelector('[data-conversation-sidebar-region="fixed-navigation"]')!;
const click = (button: HTMLElement) => act(async () => button.click());
async function openHistory() {
  await act(async () => {
    button('conversation.sidebar.more', fixedNavigation()).dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
  });
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(el => el.textContent === i18n.t('forge.history.title'));
  expect(item).toBeDefined();
  await click(item!);
}
async function markUnread(row: HTMLElement) {
  await act(async () => { row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2 })); });
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent === i18n.t('conversation.sidebar.markUnread'));
  expect(item).toBeDefined();
  await click(item!);
}

it('opens global history from the left even when no workspace exists, without preloading the history', async () => {
  const dispose = await mount(false);
  try {
    expect(browserApi.getGenerationHistoryPage).not.toHaveBeenCalled();
    await openHistory();
    expect(location.pathname).toBe('/chat/forge-history');
    expect(button('conversation.sidebar.more', fixedNavigation()).getAttribute('aria-current')).toBe('page');
    expect(document.querySelector('[data-page="forge-history"]')?.textContent).toContain(i18n.t('forge.history.empty'));
    expect(browserApi.getGenerationHistoryPage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ projectId: undefined }));
  } finally { await dispose(); }
});

it('renames and confirms deletion of a runless owner once, reflects sidebar copies, and opens the surviving same-ID run', async () => {
  const dispose = await mount(true);
  const flush = vi.spyOn(fileContentStore, 'flushAll').mockResolvedValueOnce(false).mockResolvedValue(true);
  try {
    await openHistory();
    const row = (projectId: string) => document.querySelector<HTMLElement>(`[data-page="forge-history"] li[data-project-id="${projectId}"][data-task-id="task-001"]`)!;
    expect(row('atlas') && row('ledger')).toBeTruthy();
    await click(button('conversation.sidebar.rename', row('ledger')));
    const input = row('ledger').querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, '新对账流程');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click(button('common.save', row('ledger')));
    expect(browserApi.updateTaskMetadata).toHaveBeenCalledExactlyOnceWith('ledger', 'task-001', 'ledger-instance', '新对账流程', undefined);
    const recent = (id: string) => document.querySelector(`[data-conversation-task-row="recent"][data-project-id="${id}"]`);
    expect(recent('ledger')?.textContent).toContain('新对账流程');
    await click(button('common.delete', row('ledger')));
    expect(document.querySelectorAll('[role="alertdialog"]')).toHaveLength(1);
    expect(browserApi.deleteConversationTask).not.toHaveBeenCalled();
    const confirm = () => button('conversation.sidebar.deleteConfirmAction', document.querySelector('[role="alertdialog"]')!);
    await click(confirm());
    expect(document.querySelector('[role="alertdialog"] [role="alert"]')).toBeTruthy();
    expect(browserApi.deleteConversationTask).not.toHaveBeenCalled();
    await act(async () => { const submit = confirm(); submit.click(); submit.click(); });
    expect(flush.mock.calls).toEqual([['ledger'], ['ledger']]);
    expect(browserApi.deleteConversationTask).toHaveBeenCalledExactlyOnceWith('ledger', 'task-001', 'ledger-instance');
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(row('ledger')).toBeNull();
    expect(recent('ledger')).toBeNull();
    expect(recent('atlas')).toBeTruthy();
    expect(document.querySelector('[data-conversation-task-row="pinned"][data-project-id="ledger"]')).toBeNull();
    await click(row('atlas').querySelector('button')!);
    expect(location.pathname).toContain('/chat/projects/atlas/tasks/task-001/runs/run-001');
    expect(browserApi.getConversationRun).toHaveBeenCalledExactlyOnceWith('atlas', 'task-001', 'run-001', null);
  } finally { await dispose(); }
});

it.each(['rejected', 'replaced'] as const)('keeps an explicitly unread run when the sidebar delete is %s', async outcome => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  vi.spyOn(fileContentStore, 'flushAll').mockResolvedValue(true);
  const fixture = forgeHistoryFixture();
  const recentPage = await fixture.getConversationRecentTaskPage();
  const current = { ...recentPage.tasks[0]!, canMarkUnread: true, agentIdentity: { agentType: 'codex', displayName: 'Codex', iconKey: 'codex' } };
  // A stale pinned copy can still be visible while the recent list already shows its replacement.
  const deletionTarget = outcome === 'replaced' ? { ...current, taskUuid: 'previous-instance' } : current;
  const dispose = await mount(true, { ...fixture,
    getConversationPinnedTaskPage: async () => ({ ...recentPage, tasks: [deletionTarget] }),
    getConversationRecentTaskPage: async () => ({ ...recentPage, tasks: [current] }),
    deleteConversationTask: async () => {
      if (outcome === 'rejected') throw new Error('delete rejected');
      return fixture.getConversationSidebarBootstrap();
    },
  });
  try {
    const row = (scope: string) => document.querySelector<HTMLElement>(`[data-conversation-task-row="${scope}"][data-project-id="atlas"]`)!;
    const ack = vi.spyOn(browserApi, 'acknowledgeConversationTerminalResult').mockResolvedValue({ acknowledged: true, unreadTerminalResult: null });
    vi.spyOn(browserApi, 'markConversationTaskUnread').mockResolvedValue({ eventId: 'completed-event', runId: 'run-001', kind: 'completed', occurredAt: current.lastActivityAt });
    await click(row('recent'));
    expect(document.querySelector('[data-run-page]')).not.toBeNull();
    await markUnread(row('recent'));
    expect(browserApi.markConversationTaskUnread).toHaveBeenCalledExactlyOnceWith('atlas', current.taskId, current.taskUuid);
    expect(row('recent').querySelector('[data-conversation-terminal-result="completed"]')).not.toBeNull();
    await click(row('pinned').querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t('common.delete')}"]`)!);
    await click(button('conversation.sidebar.deleteConfirmAction', document.querySelector('[role="alertdialog"]')!));
    expect(browserApi.deleteConversationTask).toHaveBeenCalledExactlyOnceWith('atlas', current.taskId, deletionTarget.taskUuid);
    expect(Boolean(document.querySelector('[role="alertdialog"] [role="alert"]'))).toBe(outcome === 'rejected');
    expect(ack).not.toHaveBeenCalled();
    expect(row('recent').querySelector('[data-conversation-terminal-result="completed"]')).not.toBeNull();
  } finally { await dispose(); }
});

it.each(['succeeds', 'fails', 'fails after the replacement was reopened'] as const)('does not disturb the replacement when the old instance mark %s', async outcome => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  const fixture = forgeHistoryFixture();
  const recent = await fixture.getConversationRecentTaskPage();
  const current = { ...recent.tasks[0]!, canMarkUnread: true, agentIdentity: { agentType: 'codex', displayName: 'Codex', iconKey: 'codex' } };
  const previous = { ...current, taskUuid: 'previous-instance' };
  const dispose = await mount(true, { ...fixture,
    getConversationPinnedTaskPage: async () => ({ ...recent, tasks: [previous] }),
    getConversationRecentTaskPage: async () => ({ ...recent, tasks: [current] }),
  });
  try {
    const row = (scope: string) => document.querySelector<HTMLElement>(`[data-conversation-task-row="${scope}"][data-project-id="atlas"]`)!;
    const result = { eventId: 'current-event', runId: 'run-001', kind: 'completed' as const, occurredAt: current.lastActivityAt! };
    let finishPrevious!: () => void;
    const api = vi.spyOn(browserApi, 'markConversationTaskUnread')
      .mockImplementationOnce(() => new Promise((resolve, reject) => {
        finishPrevious = () => outcome === 'succeeds'
          ? resolve({ ...result, eventId: 'previous-event' })
          : reject({ code: 'task.not-found', params: { projectId: previous.projectId, taskId: previous.taskId } });
      }))
      .mockResolvedValueOnce(result);
    const ack = vi.spyOn(browserApi, 'acknowledgeConversationTerminalResult').mockResolvedValue({ acknowledged: true, unreadTerminalResult: null });
    await click(row('recent'));
    expect(document.querySelector('[data-run-page]')).not.toBeNull();
    await markUnread(row('pinned'));
    await markUnread(row('recent'));
    expect(row('recent').querySelector('[data-conversation-terminal-result="completed"]')).not.toBeNull();
    const reopened = outcome === 'fails after the replacement was reopened';
    if (reopened) {
      await openHistory();
      await click(row('recent'));
      expect(ack).toHaveBeenCalledExactlyOnceWith('atlas', current.taskId, result.eventId);
      expect(row('recent').querySelector('[data-conversation-terminal-result]')).toBeNull();
    }
    await act(async () => finishPrevious());
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(ack).toHaveBeenCalledTimes(reopened ? 1 : 0);
    expect(Boolean(row('recent').querySelector('[data-conversation-terminal-result="completed"]'))).toBe(!reopened);
    expect(api.mock.calls).toEqual([['atlas', previous.taskId, previous.taskUuid], ['atlas', current.taskId, current.taskUuid]]);
  } finally { await dispose(); }
});

it('applies the current instance success even when a later click on the stale copy was rejected', async () => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  const fixture = forgeHistoryFixture();
  const recent = await fixture.getConversationRecentTaskPage();
  const current = { ...recent.tasks[0]!, canMarkUnread: true, agentIdentity: { agentType: 'codex', displayName: 'Codex', iconKey: 'codex' } };
  const previous = { ...current, taskUuid: 'previous-instance' };
  const dispose = await mount(true, { ...fixture,
    getConversationPinnedTaskPage: async () => ({ ...recent, tasks: [previous] }),
    getConversationRecentTaskPage: async () => ({ ...recent, tasks: [current] }),
  });
  try {
    const row = (scope: string) => document.querySelector<HTMLElement>(`[data-conversation-task-row="${scope}"][data-project-id="atlas"]`)!;
    let finishCurrent!: () => void;
    const api = vi.spyOn(browserApi, 'markConversationTaskUnread')
      .mockImplementationOnce(() => new Promise(resolve => { finishCurrent = () => resolve({ eventId: 'current-event', runId: 'run-001', kind: 'completed', occurredAt: current.lastActivityAt! }); }))
      .mockRejectedValueOnce({ code: 'task.not-found', params: { taskId: previous.taskId } });
    const ack = vi.spyOn(browserApi, 'acknowledgeConversationTerminalResult').mockResolvedValue({ acknowledged: true, unreadTerminalResult: null });
    await click(row('recent'));
    await markUnread(row('recent'));
    await markUnread(row('pinned'));
    expect(document.querySelector('[role="alertdialog"]')).not.toBeNull();
    await act(async () => finishCurrent());
    expect(row('recent').querySelector('[data-conversation-terminal-result="completed"]')).not.toBeNull();
    expect(row('pinned').querySelector('[data-conversation-terminal-result]')).toBeNull();
    expect(ack).not.toHaveBeenCalled();
    expect(api.mock.calls).toEqual([['atlas', current.taskId, current.taskUuid], ['atlas', previous.taskId, previous.taskUuid]]);
  } finally { await dispose(); }
});

it.each(['background', 'older mark', 'matching mark', 'rejected mark'] as const)('reconciles a terminal event delivered before the mark reply: %s', async scenario => {
  const focus = vi.spyOn(document, 'hasFocus').mockReturnValue(scenario !== 'background');
  const fixture = forgeHistoryFixture();
  const recent = await fixture.getConversationRecentTaskPage();
  const current = { ...recent.tasks[0]!, canMarkUnread: true, agentIdentity: { agentType: 'codex', displayName: 'Codex', iconKey: 'codex' } };
  const subscribe = vi.spyOn(browserApi, 'subscribeConversationTerminalResultUpdates');
  const ack = vi.spyOn(browserApi, 'acknowledgeConversationTerminalResult').mockResolvedValue({ acknowledged: true, unreadTerminalResult: null });
  let finishMark!: (result: ConversationTerminalResultVm) => void;
  let rejectMark!: () => void;
  const mark = vi.spyOn(browserApi, 'markConversationTaskUnread').mockImplementation(() => new Promise((resolve, reject) => {
    finishMark = resolve;
    rejectMark = () => reject(new Error('mark rejected'));
  }));
  const dispose = await mount(true, { ...fixture, getConversationRecentTaskPage: async () => ({ ...recent, tasks: [current] }) });
  try {
    const row = () => document.querySelector<HTMLElement>('[data-conversation-task-row="recent"][data-project-id="atlas"]')!;
    const badge = () => row().querySelector('[data-conversation-terminal-result]')?.getAttribute('data-conversation-terminal-result') ?? null;
    const failed = { eventId: 'new-failure', kind: 'failed' as const, runId: 'run-001', occurredAt: '2026-11-26T08:16:00Z' };
    await click(row());
    await markUnread(row());
    expect(mark).toHaveBeenCalledExactlyOnceWith('atlas', current.taskId, current.taskUuid);
    await act(async () => subscribe.mock.lastCall![0]({ projectId: 'atlas', taskId: current.taskId, unreadTerminalResult: failed }));
    expect(ack).not.toHaveBeenCalled(); // The pending mark may already have committed this exact event.
    expect(badge()).toBe('failed');
    await act(async () => scenario === 'rejected mark' ? rejectMark() : finishMark(scenario === 'matching mark' ? failed : {
      eventId: 'old-completion', kind: 'completed', runId: failed.runId, occurredAt: current.lastActivityAt!,
    }));
    expect(badge()).toBe(scenario === 'background' || scenario === 'matching mark' ? 'failed' : null);
    if (scenario === 'matching mark') {
      // Redelivery of the explicitly marked episode is not a new result.
      await act(async () => subscribe.mock.lastCall![0]({ projectId: 'atlas', taskId: current.taskId, unreadTerminalResult: failed }));
    }
    focus.mockReturnValue(true);
    await act(async () => { window.dispatchEvent(new Event('focus')); });
    if (scenario === 'matching mark') {
      expect(ack).not.toHaveBeenCalled();
      expect(badge()).toBe('failed');
    } else {
      expect(ack).toHaveBeenCalledExactlyOnceWith('atlas', current.taskId, failed.eventId);
      expect(badge()).toBeNull();
    }
  } finally { await dispose(); }
});

it('honors an explicit entry after issuing a mark but before receiving its reply', async () => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  const fixture = forgeHistoryFixture();
  const recent = await fixture.getConversationRecentTaskPage();
  const current = { ...recent.tasks[0]!, canMarkUnread: true, agentIdentity: { agentType: 'codex', displayName: 'Codex', iconKey: 'codex' } };
  const result = { eventId: 'marked-before-entry', kind: 'completed' as const, runId: 'run-001', occurredAt: current.lastActivityAt! };
  const ack = vi.spyOn(browserApi, 'acknowledgeConversationTerminalResult').mockResolvedValue({ acknowledged: true, unreadTerminalResult: null });
  let finishMark!: () => void;
  vi.spyOn(browserApi, 'markConversationTaskUnread').mockImplementation(() => new Promise(resolve => { finishMark = () => resolve(result); }));
  const dispose = await mount(true, { ...fixture, getConversationRecentTaskPage: async () => ({ ...recent, tasks: [current] }) });
  try {
    const row = () => document.querySelector<HTMLElement>('[data-conversation-task-row="recent"][data-project-id="atlas"]')!;
    await markUnread(row());
    await click(row());
    expect(document.querySelector('[data-run-page]')).not.toBeNull();
    await act(async () => finishMark());
    expect(ack).toHaveBeenCalledExactlyOnceWith('atlas', current.taskId, result.eventId);
    expect(row().querySelector('[data-conversation-terminal-result]')).toBeNull();
  } finally { await dispose(); }
});

it('can mark the first live terminal result unread after it is acknowledged without reloading rows', async () => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  const fixture = forgeHistoryFixture();
  const recent = await fixture.getConversationRecentTaskPage();
  const current = { ...recent.tasks[0]!, canMarkUnread: false, agentIdentity: { agentType: 'codex', displayName: 'Codex', iconKey: 'codex' } };
  const result = { eventId: 'first-result', kind: 'failed' as const, runId: 'run-001', occurredAt: current.lastActivityAt! };
  const subscribe = vi.spyOn(browserApi, 'subscribeConversationTerminalResultUpdates');
  const ack = vi.spyOn(browserApi, 'acknowledgeConversationTerminalResult').mockResolvedValue({ acknowledged: true, unreadTerminalResult: null });
  const mark = vi.spyOn(browserApi, 'markConversationTaskUnread').mockResolvedValue(result);
  const dispose = await mount(true, { ...fixture, getConversationRecentTaskPage: async () => ({ ...recent, tasks: [current] }) });
  try {
    const row = () => document.querySelector<HTMLElement>('[data-conversation-task-row="recent"][data-project-id="atlas"]')!;
    await click(row());
    await act(async () => subscribe.mock.lastCall![0]({ projectId: 'atlas', taskId: current.taskId, unreadTerminalResult: result }));
    expect(ack).toHaveBeenCalledExactlyOnceWith('atlas', current.taskId, result.eventId);
    expect(row().querySelector('[data-conversation-terminal-result]')).toBeNull();
    await markUnread(row());
    expect(mark).toHaveBeenCalledExactlyOnceWith('atlas', current.taskId, current.taskUuid);
    expect(row().querySelector('[data-conversation-terminal-result="failed"]')).not.toBeNull();
  } finally { await dispose(); }
});

it('surfaces an unsuperseded mark failure without projecting unread', async () => {
  const fixture = forgeHistoryFixture();
  const recent = await fixture.getConversationRecentTaskPage();
  const current = { ...recent.tasks[0]!, canMarkUnread: true, agentIdentity: { agentType: 'codex', displayName: 'Codex', iconKey: 'codex' } };
  const dispose = await mount(true, { ...fixture, getConversationRecentTaskPage: async () => ({ ...recent, tasks: [current] }) });
  try {
    vi.spyOn(browserApi, 'markConversationTaskUnread').mockRejectedValue({ code: 'task.not-found', params: { taskId: current.taskId } });
    const row = document.querySelector<HTMLElement>('[data-conversation-task-row="recent"][data-project-id="atlas"]')!;
    await markUnread(row);
    expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(i18n.t('common.operationFailed'));
    expect(row.querySelector('[data-conversation-terminal-result]')).toBeNull();
  } finally { await dispose(); }
});

it('does not present a run response that lands after its task was deleted mid-flight', async () => {
  let releaseRun: ((run: ConversationRunVm) => void) | null = null;
  const flush = vi.spyOn(fileContentStore, 'flushAll').mockResolvedValue(true);
  const dispose = await mount(true);
  try {
    vi.spyOn(browserApi, 'getConversationRun').mockImplementation(() => new Promise<ConversationRunVm>((resolve) => {
      releaseRun = (run) => { releaseRun = null; resolve(run); };
    }));
    await openHistory();
    const row = (projectId: string) => document.querySelector<HTMLElement>(`[data-page="forge-history"] li[data-project-id="${projectId}"][data-task-id="task-001"]`)!;
    // Open the atlas run; its getConversationRun response is held pending.
    await click(row('atlas').querySelector('button')!);
    expect(location.pathname).toContain('/chat/projects/atlas/tasks/task-001/runs/run-001');
    expect(releaseRun).toBeTypeOf('function');
    // Delete the very task whose run response is still in flight, from the sidebar row.
    const sidebarRow = document.querySelector<HTMLElement>('[data-conversation-task-row="pinned"][data-project-id="atlas"]');
    expect(sidebarRow).toBeTruthy();
    await click(sidebarRow!.querySelector('button[aria-label="' + i18n.t('common.delete') + '"]')!);
    const confirm = () => button('conversation.sidebar.deleteConfirmAction', document.querySelector('[role="alertdialog"]')!);
    await act(async () => { const submit = confirm(); submit.click(); submit.click(); });
    expect(flush.mock.calls).toEqual([['atlas']]);
    expect(browserApi.deleteConversationTask).toHaveBeenCalledExactlyOnceWith('atlas', 'task-001', 'atlas-instance');
    // Deletion navigated back home while the run response was still in flight.
    expect(location.pathname).not.toContain('/chat/projects/atlas');
    // The late run response lands now; it must not present the deleted run or raise a global error.
    await act(async () => { releaseRun?.(structuredClone(mockErrorBlockedConversationRun) as ConversationRunVm); });
    expect(location.pathname).not.toContain('/chat/projects/atlas');
    expect(document.querySelector('[role="alert"]')).toBeNull();
  } finally { await dispose(); }
});
