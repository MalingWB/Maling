/** @vitest-environment jsdom */
import { act, StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { AppProviders } from '@/components/AppProviders';
import type { RemoteIssueVm, RemoteTaskVm } from '@/types';
import i18n from '@/i18n';

vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));

function remoteBoard(category = 'todo', queued = true) {
  const workspace = { id: 'board', name: 'Board', slug: 'board', provider: 'claude-acp' };
  const card: RemoteIssueVm = { issueId: 'original-issue', title: 'Remote issue', issueKey: 'EX-1', status: category, statusCategory: category,
    assigneeType: 'agent', assigneeName: null, statusName: null, position: 0, updatedAt: '2026-01-01T00:00:00Z', kind: null };
  const task: RemoteTaskVm = { id: 'remote', issueRef: card.issueId, status: 'queued', workspaceId: 'board', title: '测试指派',
    requirement: '测试指派\n\n【指派说明】\n请优先按以下范围执行：\n111\n\n【任务内容】\n测试',
    lastActivityAt: null, localTaskId: null, runId: null, projectId: null, kind: 'test', readiness: false, attachments: [], dpmsLinkPending: false };
  const board = { source: 'multica', bindingGeneration: 17, connected: true, authInvalidated: false, workspaces: [workspace], lastActiveWorkspaceId: workspace.id,
    boardsByWorkspace: { board: { syncComplete: true, issues: [card] } } };
  const boardRead = vi.spyOn(browserApi, 'getRemoteIssueBoard').mockResolvedValue(board);
  const summary = vi.spyOn(browserApi, 'getRemoteExecutionSummary').mockResolvedValue({ bindingGeneration: 17, runtimeId: 'rid', workspaceId: 'board', syncComplete: true, tasks: queued ? [{ ...task, requirement: null }] : [] });
  vi.spyOn(browserApi, 'getRemoteExecutionHistory').mockResolvedValue({ bindingGeneration: 17, runtimeId: 'rid', workspaceId: 'board', syncComplete: true, tasks: [] });
  const detail = vi.spyOn(browserApi, 'getRemoteTaskRequirement').mockResolvedValue(task);
  const dispatch = vi.spyOn(browserApi, 'rerunRemoteIssue');
  return { task, card, board, boardRead, detail, dispatch, summary };
}
function stubDom() {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
}
async function withBoardPage(check: (host: HTMLElement) => Promise<void>) {
  stubDom();
  window.history.replaceState(null, '', '/chat/remote-tasks');
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    await act(async () => root.render(<StrictMode><AppProviders><App /></AppProviders></StrictMode>));
    await check(host);
  } finally {
    await act(async () => root.unmount()); host.remove(); vi.restoreAllMocks(); vi.unstubAllGlobals();
  }
}
function buttonByText(host: HTMLElement, key: string) {
  return Array.from(host.querySelectorAll('button')).find(button => button.textContent === i18n.t(key));
}
function action(host: HTMLElement, name = 'executeTask') {
  return host.querySelector<HTMLButtonElement>('button[aria-label="' + i18n.t('conversation.sidebar.remoteTasks.' + name) + '"]');
}

it('returns only the launched run locator at the remote execution boundary', async () => {
  const result = await browserApi.startRemoteConversationRun({ projectId: 'remote-test', content: 'Launch', runMode: 'direct' }, 'remote', 'board', [], 17, 'original-issue', 'rid');
  expect(result.status).toBe('confirmed');
  expect(Object.keys(result.locator!).sort()).toEqual(['projectId', 'runId', 'taskId', 'taskUuid']);
});

it('offers a pre-attached connection only on an ordinary send draft', async () => {
  stubDom();
  remoteBoard();
  const connection = await browserApi.createServerConnection({ name: 'Fixture', host: 'example.invalid', port: 22, username: 'demo', authMethod: 'password', env: 'test' });
  window.history.replaceState(null, '', '/chat/remote-tasks');
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const button = (key: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t(key)}"]`);
  const offersConnection = async () => {
    await act(async () => { button('acp.addMenu')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })); });
    const menu = document.querySelector<HTMLElement>('[role="menu"]')!;
    const offered = [...menu.querySelectorAll('[role="menuitem"]')].some(el => el.textContent === i18n.t('connections.reference.attach'));
    await act(async () => { menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    return offered;
  };
  try {
    await act(async () => root.render(<StrictMode><AppProviders><App /></AppProviders></StrictMode>));
    await act(async () => action(host)!.click());
    const unbind = button('conversation.composer.removeRemoteBinding');
    expect(unbind).not.toBeNull();
    expect(await offersConnection()).toBe(false);
    await act(async () => unbind!.click());
    expect(await offersConnection()).toBe(true);
    await act(async () => {
      window.history.pushState(null, '', '/chat/scheduled-tasks/new');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(host.querySelector('[data-conversation-composer="quick"]')).not.toBeNull();
    expect(await offersConnection()).toBe(false);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    await browserApi.deleteServerConnection(connection.id);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
}, 20_000);

async function editDraft(input: HTMLTextAreaElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

it.each([
  { outcome: 'confirmed', edit: null },
  { outcome: 'unknown', edit: '用户编辑后的需求\n只执行这一项' },
  { outcome: 'unknown-after-rebind', edit: null },
] as const)('sends the current remote draft exactly once and consumes it on $outcome', async ({ outcome, edit }) => {
  const { task, dispatch } = remoteBoard();
  stubDom();
  vi.spyOn(browserApi, 'getConversationRunMode').mockResolvedValue({ mode: 'direct', directConfig: { agentType: 'claude-acp' } });
  const started = vi.spyOn(browserApi, 'startRemoteConversationRun').mockImplementation(async input => {
    const locator = { projectId: input.projectId, taskId: 'launched', taskUuid: 'task-uuid', runId: 'run-001' };
    return outcome === 'confirmed' ? { status: 'confirmed', locator } : { status: 'unknown', locator: outcome === 'unknown' ? locator : null };
  });
  const create = vi.spyOn(browserApi, 'createConversationRun');
  const snapshot = await browserApi.getConversationRun('default', 'mock-task', 'run-052');
  const read = vi.spyOn(browserApi, 'getConversationRun')
    .mockRejectedValueOnce(new Error('projection unavailable'))
    .mockResolvedValue({ ...snapshot, projectId: 'default', taskId: 'launched', taskUuid: 'task-uuid', runId: 'run-001' });
  window.history.replaceState(null, '', '/chat/remote-tasks');
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    await act(async () => root.render(<StrictMode><AppProviders><App /></AppProviders></StrictMode>));
    await act(async () => action(host)!.click());
    const composer = () => host.querySelector<HTMLElement>('[data-conversation-composer="quick"]')!;
    const input = composer().querySelector('textarea')!;
    expect(input.value).toBe(task.requirement);
    if (edit !== null) await editDraft(input, edit);
    const send = Array.from(composer().querySelectorAll('button')).find(b => b.textContent === i18n.t('acp.send'))!;
    expect(send.disabled).toBe(false);
    const sourcePath = location.pathname;
    await act(async () => send.click());
    expect(started).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ projectId: 'default', content: edit ?? task.requirement }), 'remote', 'board', [], 17, 'original-issue', 'rid');
    expect(dispatch).not.toHaveBeenCalled();
    if (outcome !== 'confirmed') {
      const notice = document.querySelector('[role="alertdialog"]');
      expect(notice?.textContent).toContain(i18n.t('conversation.composer.startUnconfirmed', { page: i18n.t('conversation.sidebar.remoteTaskManagement') }));
      const close = Array.from(notice!.querySelectorAll('button')).find(b => b.textContent === i18n.t('common.close'))!;
      await act(async () => close.click());
    }
    if (outcome !== 'unknown-after-rebind') {
      expect(location.pathname).toBe('/chat/projects/default/tasks/launched/runs/run-001');
      expect(read).toHaveBeenCalledWith('default', 'launched', 'run-001', null);
      const retry = Array.from(host.querySelectorAll('button')).find(b => b.textContent === i18n.t('common.retry'));
      expect(retry, 'retry the failed detail read in the target page').toBeDefined();
      expect(read).toHaveBeenCalledTimes(1);
      await act(async () => retry!.click());
      expect(read).toHaveBeenCalledTimes(2);
      expect(read).toHaveBeenLastCalledWith('default', 'launched', 'run-001', null);
      expect(host.contains(retry!)).toBe(false);
    } else {
      expect(read).not.toHaveBeenCalled();
      expect(location.pathname).toBe(sourcePath);
    }
    await act(async () => {
      window.history.pushState(null, '', '/chat');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect(composer().querySelector('textarea')?.value).toBe('');
    expect(composer().querySelector(`[aria-label="${i18n.t('conversation.composer.removeRemoteBinding')}"]`)).toBeNull();
    const emptySend = Array.from(composer().querySelectorAll('button')).find(b => b.textContent === i18n.t('acp.send'))!;
    await act(async () => emptySend.click());
    expect(started).toHaveBeenCalledTimes(1);
    expect(create).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount()); host.remove(); vi.restoreAllMocks(); vi.unstubAllGlobals();
  }
}, 20_000);

it.each(['todo', 'done', 'blocked', 'cancelled'])('enters preparation immediately for %s, waiting for only the returned ID', async category => {
  const { task, card, detail, summary, dispatch } = remoteBoard(category, category === 'done');
  let accept!: (id: string) => void;
  dispatch.mockReturnValue(new Promise<string>(resolve => { accept = resolve; }));
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun');
  const create = vi.spyOn(browserApi, 'createConversationRun');
  await withBoardPage(async host => {
    const button = action(host, category === 'todo' ? 'executeTask' : 'rerunTask');
    expect(button).not.toBeNull();
    await act(async () => { button!.click(); button!.click(); });
    expect(location.pathname).toBe('/chat');
    expect(host.querySelector('[role="status"]')?.textContent).toBeTruthy();
    expect(host.querySelector('[data-conversation-composer="quick"]')).toBeNull();
    expect(dispatch).toHaveBeenCalledExactlyOnceWith('board', card.issueId, 17, expect.any(String), 'rid');
    expect(detail).not.toHaveBeenCalled();
    const priorReads = summary.mock.calls.length;
    card.statusCategory = 'backlog'; // a hidden category need not revoke an already selected request
    const pending = { ...task, requirement: null };
    summary.mockResolvedValue({ bindingGeneration: 17, runtimeId: 'rid', workspaceId: 'board', syncComplete: true, tasks: [pending, { ...pending, id: 'new' }] });
    detail.mockResolvedValue({ ...task, id: 'new' });
    await act(async () => accept('new'));
    expect(summary.mock.calls.length - priorReads).toBe(1);
    expect(detail).toHaveBeenCalledExactlyOnceWith('new', 'board', 17, card.issueId, 'rid');
    expect(host.querySelector('textarea')?.value).toBe(task.requirement);
    expect(start).not.toHaveBeenCalled();
    expect(create).not.toHaveBeenCalled();
  });
}, 20_000);

it('waits for the confirmed ID in a complete local summary; recheck and send never select a sibling', async () => {
  const { task, detail, summary, dispatch, boardRead } = remoteBoard('done');
  dispatch.mockResolvedValue('T2');
  const exact = { ...task, id: 'T2', title: 'Only this title', requirement: null, attachments: [{ id: 'A2', filename: 'T2.txt', contentType: null }] };
  detail.mockResolvedValue(exact);
  vi.spyOn(browserApi, 'getConversationRunMode').mockResolvedValue({ mode: 'direct', directConfig: { agentType: 'claude-acp' } });
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun').mockResolvedValue({ status: 'unknown', locator: null });
  await withBoardPage(async host => {
    const before = boardRead.mock.calls.length;
    const snapshot = { bindingGeneration: 17, runtimeId: 'rid', workspaceId: 'board', syncComplete: true, tasks: [task, { ...task, id: 'T3' }] };
    summary.mockResolvedValue(snapshot);
    await act(async () => action(host, 'rerunTask')!.click());
    expect(host.querySelector('textarea')).toBeNull();
    expect(detail).not.toHaveBeenCalled();
    summary.mockResolvedValue({ ...snapshot, syncComplete: false, tasks: [exact] });
    await act(async () => buttonByText(host, 'common.refresh')!.click());
    expect(detail).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
    summary.mockResolvedValue({ ...snapshot, tasks: [...snapshot.tasks, exact] });
    await act(async () => window.dispatchEvent(new Event('focus')));
    expect(detail).toHaveBeenCalledExactlyOnceWith('T2', 'board', 17, 'original-issue', 'rid');
    expect(host.querySelector('textarea')?.value).toBe(exact.title);
    expect(host.textContent).toContain('T2.txt');
    const exclude = i18n.t('conversation.composer.excludeRemoteAttachment', { name: 'T2.txt' });
    await act(async () => host.querySelector<HTMLButtonElement>('button[aria-label="' + exclude + '"]')!.click());
    expect(boardRead).toHaveBeenCalledTimes(before);
    expect(start).not.toHaveBeenCalled();
    await act(async () => buttonByText(host, 'acp.send')!.click());
    expect(start).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ content: exact.title }), 'T2', 'board', ['A2'], 17, 'original-issue', 'rid');
    expect(dispatch).toHaveBeenCalledTimes(1);
  });
});

it.each(['binding', 'workspace', 'runtime', 'lost-runtime', 'issue', 'claimed', 'blocked sibling'] as const)('rejects the dispatched ID with a mismatched %s', async mismatch => {
  const { task, detail, summary, dispatch } = remoteBoard('done');
  dispatch.mockResolvedValue('T2');
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun');
  await withBoardPage(async host => {
    const exact = { ...task, id: 'T2', issueRef: mismatch === 'issue' ? 'other' : task.issueRef, status: mismatch === 'claimed' ? 'running' : 'queued' };
    summary.mockResolvedValue({ bindingGeneration: mismatch === 'binding' ? 18 : 17, runtimeId: mismatch === 'runtime' ? 'other-runtime' : mismatch === 'lost-runtime' ? null : 'rid', workspaceId: mismatch === 'workspace' ? 'other' : 'board', syncComplete: mismatch !== 'lost-runtime',
      tasks: mismatch === 'blocked sibling' ? [exact, { ...task, status: 'running' }] : [exact] });
    await act(async () => action(host, 'rerunTask')!.click());
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(i18n.t('remote.taskManagement.prepareExpired'));
    expect(host.querySelector('textarea')).toBeNull();
    expect(detail).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
  });
});

it.each(['cancel', 'revoke'] as const)('ignores slow details for the exact original queued task after %s', async end => {
  const { task, detail, dispatch, summary } = remoteBoard();
  let finish!: (task: RemoteTaskVm) => void;
  detail.mockReturnValue(new Promise(resolve => { finish = resolve; }));
  const settingsEvents = vi.spyOn(browserApi, 'subscribeRemoteSourceSettingsUpdates');
  const start = vi.spyOn(browserApi, 'startRemoteConversationRun');
  await withBoardPage(async host => {
    const before = summary.mock.calls.length;
    await act(async () => action(host)!.click());
    expect(location.pathname).toBe('/chat');
    expect(host.querySelector('textarea')).toBeNull();
    expect(detail).toHaveBeenCalledExactlyOnceWith(task.id, 'board', 17, 'original-issue', 'rid');
    expect(summary).toHaveBeenCalledTimes(before);
    if (end === 'cancel') {
      await act(async () => buttonByText(host, 'conversation.sidebar.remoteTaskManagement')!.click());
      expect(location.pathname).toBe('/chat/remote-tasks');
      await act(async () => { window.history.pushState(null, '', '/chat'); window.dispatchEvent(new PopStateEvent('popstate')); });
      await editDraft(host.querySelector('textarea')!, 'My local draft');
      await act(async () => finish(task));
      expect(host.querySelector('textarea')?.value).toBe('My local draft');
    } else {
      const settings = await browserApi.getMulticaSettings();
      vi.spyOn(browserApi, 'getMulticaSettings').mockResolvedValue({ ...settings, connected: false, workspaces: [] });
      const calls = settingsEvents.mock.calls as unknown as Array<[() => void]>;
      await act(async () => calls.at(-1)![0]());
      await act(async () => finish(task));
      expect(host.querySelector('textarea')).toBeNull();
      expect(host.querySelector('[role="alert"]')?.textContent).toBe(i18n.t('remote.taskManagement.prepareExpired'));
    }
    expect(dispatch).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
  });
});

it.each(['known', 'unknown'] as const)('allows only a read-only recheck after timeout when the returned ID is %s', async kind => {
  const { task, detail, dispatch, summary } = remoteBoard('done');
  let accept!: (id: string) => void;
  dispatch.mockReturnValue(new Promise(resolve => { accept = resolve; }));
  await withBoardPage(async host => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      await act(async () => action(host, 'rerunTask')!.click());
      if (kind === 'known') await act(async () => accept('T2'));
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
      const key = kind === 'known' ? 'prepareTimeout' : 'receiptPending';
      expect(host.querySelector('[role="alert"]')?.textContent).toBe(i18n.t('remote.taskManagement.' + key));
      expect(host.querySelector('textarea')).toBeNull();
      expect(detail).not.toHaveBeenCalled();
      const exact = { ...task, id: 'T2' };
      summary.mockResolvedValue({ bindingGeneration: 17, runtimeId: 'rid', workspaceId: 'board', syncComplete: true, tasks: [task, exact] });
      detail.mockResolvedValue(exact);
      if (kind === 'known') {
        await act(async () => buttonByText(host, 'common.refresh')!.click());
        expect(detail).toHaveBeenCalledExactlyOnceWith('T2', 'board', 17, 'original-issue', 'rid');
        expect(host.querySelector('textarea')?.value).toBe(task.requirement);
      } else {
        await act(async () => accept('T2'));
        expect(detail).toHaveBeenCalledTimes(1);
        expect(host.querySelector('textarea')?.value).toBe(task.requirement);
      }
      expect(dispatch).toHaveBeenCalledTimes(1);
    } finally { vi.useRealTimers(); }
  });
});

it.each(['remote.rerun-rejected', 'remote.rerun-accepted-unlinked', 'remote.rerun-unconfirmed'] as const)('reports %s without a retry or a fallback to the old queued task', async code => {
  const { detail, dispatch } = remoteBoard('done');
  dispatch.mockRejectedValue({ code, params: {} });
  await withBoardPage(async host => {
    await act(async () => action(host, 'rerunTask')!.click());
    await act(async () => window.dispatchEvent(new Event('focus')));
    const message = code === 'remote.rerun-unconfirmed' ? 'remote.taskManagement.rerunUnconfirmed' : 'errors.' + code;
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(i18n.t(message));
    expect(buttonByText(host, 'common.refresh')).toBeUndefined();
    expect(host.querySelector('textarea')).toBeNull();
    expect(detail).not.toHaveBeenCalled();
    expect(dispatch).toHaveBeenCalledTimes(1);
  });
});

it('never prepares a late POST result after returning to the board and selecting another attempt', async () => {
  const { task, detail, dispatch, summary } = remoteBoard('done');
  let first!: (id: string) => void;
  dispatch.mockReturnValueOnce(new Promise(resolve => { first = resolve; })).mockResolvedValue('T3');
  await withBoardPage(async host => {
    await act(async () => action(host, 'rerunTask')!.click());
    await act(async () => buttonByText(host, 'conversation.sidebar.remoteTaskManagement')!.click());
    const next = { ...task, id: 'T3', requirement: 'Second attempt' };
    summary.mockResolvedValue({ bindingGeneration: 17, runtimeId: 'rid', workspaceId: 'board', syncComplete: true, tasks: [task, next] });
    detail.mockResolvedValue(next);
    await act(async () => action(host, 'rerunTask')!.click());
    expect(host.querySelector('textarea')?.value).toBe(next.requirement);
    await act(async () => first('T2'));
    expect(detail).toHaveBeenCalledExactlyOnceWith('T3', 'board', 17, 'original-issue', 'rid');
    expect(host.querySelector('textarea')?.value).toBe(next.requirement);
    expect(dispatch).toHaveBeenCalledTimes(2);
  });
});

it('discovers a later local pending task without an event; background tabs and slow details never poll', async () => {
  const { task, summary, detail, dispatch } = remoteBoard('done');
  dispatch.mockResolvedValue('T2');
  const exact = { ...task, id: 'T2' };
  const taskEvents = vi.spyOn(browserApi, 'subscribeRemoteTaskUpdates');
  let finish!: (value: RemoteTaskVm) => void;
  detail.mockReturnValue(new Promise(resolve => { finish = resolve; }));
  await withBoardPage(async host => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      await act(async () => action(host, 'rerunTask')!.click());
      const before = summary.mock.calls.length;
      const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
      await act(async () => { await vi.advanceTimersByTimeAsync(6000); });
      expect(summary).toHaveBeenCalledTimes(before);
      visibility.mockReturnValue('visible');
      await act(async () => document.dispatchEvent(new Event('visibilitychange')));
      summary.mockResolvedValue({ bindingGeneration: 17, runtimeId: 'rid', workspaceId: 'board', syncComplete: true, tasks: [exact] });
      await act(async () => { await vi.advanceTimersByTimeAsync(6000); });
      expect(detail).toHaveBeenCalledTimes(1);
      const found = summary.mock.calls.length;
      const listeners = taskEvents.mock.calls as unknown as Array<[(origin?: string) => void]>;
      await act(async () => { listeners.at(-1)![0]('unrelated-board'); window.dispatchEvent(new Event('focus')); await vi.advanceTimersByTimeAsync(6000); });
      await act(async () => finish(exact));
      expect(host.querySelector('textarea')?.value).toBe(task.requirement);
      expect(summary).toHaveBeenCalledTimes(found);
      expect(detail).toHaveBeenCalledTimes(1);
      expect(dispatch).toHaveBeenCalledTimes(1);
    } finally { vi.useRealTimers(); }
  });
});

it.each(['detail error', 'detail flag', 'dispatched summary'] as const)('directs unsupported cloud workflow node tasks to Multica without preparing or retrying (%s)', async source => {
  const dispatched = source === 'dispatched summary';
  const { task, summary, detail, dispatch } = remoteBoard(dispatched ? 'done' : 'todo');
  if (dispatched) dispatch.mockResolvedValue('node');
  else if (source === 'detail flag') detail.mockResolvedValueOnce({ ...task, nodeDeliveryUnavailable: true });
  else detail.mockRejectedValueOnce({ code: 'multica.node-delivery-unavailable', params: {} });
  await withBoardPage(async host => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      if (dispatched) {
        const node = { ...task, id: 'node', nodeDeliveryUnavailable: true };
        summary.mockResolvedValue({ bindingGeneration: 17, runtimeId: 'rid', workspaceId: 'board', syncComplete: true, tasks: [task, node] });
        detail.mockResolvedValue(node);
      }
      await act(async () => action(host, dispatched ? 'rerunTask' : 'executeTask')!.click());
      await act(async () => {
        window.dispatchEvent(new Event('focus'));
        await vi.advanceTimersByTimeAsync(30_000);
      });
      expect(host.querySelector('[role="alert"]')?.textContent).toBe('当前版本暂不支持执行云端工作流节点任务，请前往 Multica 处理。');
      expect(buttonByText(host, 'common.refresh')).toBeUndefined();
      expect(host.querySelector('[data-conversation-composer="quick"]')).toBeNull();
      expect(detail).toHaveBeenCalledTimes(dispatched ? 0 : 1);
      expect(dispatch).toHaveBeenCalledTimes(dispatched ? 1 : 0);
    } finally { vi.useRealTimers(); }
  });
}, 20_000);

it('keeps a transient detail failure on the same task and runtime for read-only retry', async () => {
  const { task, detail, dispatch } = remoteBoard();
  detail.mockRejectedValueOnce({ code: 'multica.network-failed', params: { message: 'timeout' } }).mockResolvedValue(task);
  await withBoardPage(async host => {
    await act(async () => action(host)!.click());
    expect(host.querySelector('textarea')).toBeNull();
    await act(async () => buttonByText(host, 'common.refresh')!.click());
    expect(host.querySelector('textarea')?.value).toBe(task.requirement);
    expect(detail).toHaveBeenCalledTimes(2);
    expect(dispatch).not.toHaveBeenCalled();
  });
});
