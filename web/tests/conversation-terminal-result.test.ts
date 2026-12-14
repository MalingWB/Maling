import { describe, expect, it } from 'vitest';

import { conversationSidebarTerminalResultDotClass } from '@/components/conversation/ConversationSidebar';
import { conversationTerminalResultAcknowledgementTarget } from '@/lib/conversation-navigation';
import {
  applyConversationSidebarTaskUnread,
  applyConversationSidebarTerminalResultAcknowledgement,
  applyConversationSidebarTerminalResultUpdate,
} from '@/lib/conversation-sidebar-activity';
import type {
  ConversationPage,
  ConversationSidebarVm,
  ConversationTaskRowVm,
  ConversationTerminalResultVm,
} from '@/types';

function terminalResult(eventId: string, kind: ConversationTerminalResultVm['kind'] = 'completed') {
  return {
    eventId,
    runId: 'run-001',
    kind,
    occurredAt: '2026-08-18T10:00:00Z',
  } satisfies ConversationTerminalResultVm;
}

function task(unreadTerminalResult: ConversationTerminalResultVm | null): ConversationTaskRowVm {
  return {
    projectId: 'project-001',
    taskId: 'task-001',
    taskUuid: 'task-uuid-001',
    title: 'Direct conversation',
    autoTitle: false,
    runMode: 'direct',
    agentIdentity: { agentType: 'codex', displayName: 'Codex', iconKey: 'codex' },
    unreadTerminalResult,
    latestRun: {
      runId: 'run-001',
      status: 'completed',
      outcome: 'success',
      startedAt: '2026-08-18T09:00:00Z',
      updatedAt: '2026-08-18T10:00:00Z',
      resumable: false,
    },
    runs: [],
    pinned: true,
    pinnedOrder: 0,
  };
}

function sidebar(unreadTerminalResult: ConversationTerminalResultVm | null): ConversationSidebarVm {
  const row = task(unreadTerminalResult);
  return {
    workspaces: [{ projectId: 'project-001', workspacePath: 'D:/project', name: 'Project' }],
    pinnedTasks: [row],
    tasksByWorkspace: { 'project-001': [{ ...row }] },
  };
}

describe('Direct unread terminal result', () => {
  it('keeps background replies unread while hidden or reading history', () => {
    const current = sidebar(terminalResult('background:1', 'new-message'));
    const page = { kind: 'conversation-run', projectId: 'project-001', taskId: 'task-001', taskUuid: 'task-uuid-001', runId: 'run-001' } as const;
    expect(conversationTerminalResultAcknowledgementTarget(current, page, page, { foreground: false, atBottom: true })).toBeNull();
    expect(conversationTerminalResultAcknowledgementTarget(current, page, page, { foreground: true, atBottom: false })).toBeNull();
    expect(conversationTerminalResultAcknowledgementTarget(current, page, page, { foreground: true, atBottom: true })?.eventId).toBe('background:1');
  });
  it('projects a terminal update into pinned and workspace task rows', () => {
    const result = terminalResult('event-001', 'failed');
    const next = applyConversationSidebarTerminalResultUpdate(sidebar(null), {
      projectId: 'project-001',
      taskId: 'task-001',
      unreadTerminalResult: result,
    });

    expect(next.pinnedTasks[0]?.unreadTerminalResult).toEqual(result);
    expect(next.tasksByWorkspace['project-001']?.[0]?.unreadTerminalResult).toEqual(result);
  });

  it.each(['workflow', 'auto', 'direct without agent'] as const)('does not grant mark-unread capability for %s on a live result', mode => {
    const current = sidebar(null);
    const row = current.pinnedTasks[0]!;
    current.pinnedTasks = [{ ...row, runMode: mode === 'direct without agent' ? 'direct' : mode,
      agentIdentity: mode === 'direct without agent' ? null : row.agentIdentity, canMarkUnread: false }];
    const next = applyConversationSidebarTerminalResultUpdate(current, {
      projectId: row.projectId, taskId: row.taskId, unreadTerminalResult: terminalResult('event-001'),
    });
    expect(next.pinnedTasks[0]?.canMarkUnread).toBe(false);
  });

  it('restores an explicit unread mark across pinned, workspace, and recent rows without reordering', () => {
    const other = { ...task(null), taskId: 'task-002', taskUuid: 'task-uuid-002', pinned: false, pinnedOrder: null, lastActivityAt: '2026-08-18T10:01:00Z' };
    const target = { ...task(null), pinned: false, pinnedOrder: null, lastActivityAt: '2026-08-18T10:00:00Z' };
    const pinnedTarget = task(null);
    const pinnedOther = { ...other, pinned: true, pinnedOrder: 1 };
    const current: ConversationSidebarVm = {
      ...sidebar(null),
      pinnedTasks: [pinnedTarget, pinnedOther],
      tasksByWorkspace: { 'project-001': [other, target] },
      recentTasks: [
        { ...other, workspaceName: 'Project' },
        { ...target, workspaceName: 'Project' },
      ],
    };
    const result = terminalResult('event-001', 'failed');

    const next = applyConversationSidebarTaskUnread(current, 'project-001', 'task-001', result, 'task-uuid-001');

    expect(next.pinnedTasks[0]?.unreadTerminalResult).toEqual(result);
    expect(next.tasksByWorkspace['project-001']?.map((row) => row.taskId)).toEqual(['task-002', 'task-001']);
    expect(next.tasksByWorkspace['project-001']?.[1]?.unreadTerminalResult).toEqual(result);
    expect(next.tasksByWorkspace['project-001']?.[1]?.lastActivityAt).toBe('2026-08-18T10:00:00Z');
    expect(next.recentTasks?.map((row) => row.taskId)).toEqual(['task-002', 'task-001']);
    expect(next.recentTasks?.[1]?.unreadTerminalResult).toEqual(result);
    // Unchanged rows keep their identity so memoized rows do not re-render.
    expect(next.pinnedTasks[1]).toBe(current.pinnedTasks[1]);
  });

  it('advances activity time and moves the row to the front when a background reply carries task activity', () => {
    const background = { ...task(null), taskId: 'task-002', taskUuid: 'task-uuid-002', pinned: false, pinnedOrder: null, lastActivityAt: '2026-08-18T09:59:00Z' };
    const latest = { ...task(null), pinned: false, pinnedOrder: null, lastActivityAt: '2026-08-18T10:00:00Z' };
    const current: ConversationSidebarVm = { ...sidebar(null), pinnedTasks: [], tasksByWorkspace: { 'project-001': [latest, background] } };
    const result = terminalResult('background:2', 'new-message');

    const next = applyConversationSidebarTerminalResultUpdate(current, {
      projectId: 'project-001',
      taskId: 'task-002',
      unreadTerminalResult: result,
      taskActivityAt: '2026-08-18T10:01:00Z',
    });

    expect(next.tasksByWorkspace['project-001']?.map((row) => row.taskId)).toEqual(['task-002', 'task-001']);
    expect(next.tasksByWorkspace['project-001']?.[0]).toMatchObject({ lastActivityAt: '2026-08-18T10:01:00Z', unreadTerminalResult: result });
  });

  it('keeps order when a terminal update carries no newer task activity', () => {
    const background = { ...task(null), taskId: 'task-002', taskUuid: 'task-uuid-002', pinned: false, pinnedOrder: null, lastActivityAt: '2026-08-18T09:59:00Z' };
    const latest = { ...task(null), pinned: false, pinnedOrder: null, lastActivityAt: '2026-08-18T10:00:00Z' };
    const current: ConversationSidebarVm = { ...sidebar(null), pinnedTasks: [], tasksByWorkspace: { 'project-001': [latest, background] } };

    for (const taskActivityAt of [undefined, null, '2026-08-18T09:58:00Z']) {
      const next = applyConversationSidebarTerminalResultUpdate(current, {
        projectId: 'project-001', taskId: 'task-002', unreadTerminalResult: terminalResult('event-003', 'failed'), taskActivityAt,
      });
      expect(next.tasksByWorkspace['project-001']?.map((row) => row.taskId)).toEqual(['task-001', 'task-002']);
      expect(next.tasksByWorkspace['project-001']?.[1]?.lastActivityAt).toBe('2026-08-18T09:59:00Z');
    }
  });

  it('clears only the matching event and preserves a newer result against a stale acknowledgement', () => {
    const current = sidebar(terminalResult('event-002', 'failed'));
    expect(applyConversationSidebarTerminalResultAcknowledgement(
      current,
      'project-001',
      'task-001',
      'event-001',
      null,
    )).toBe(current);

    const cleared = applyConversationSidebarTerminalResultAcknowledgement(
      current,
      'project-001',
      'task-001',
      'event-002',
      null,
    );
    expect(cleared.pinnedTasks[0]?.unreadTerminalResult).toBeNull();
    expect(cleared.tasksByWorkspace['project-001']?.[0]?.unreadTerminalResult).toBeNull();
  });

  it('acknowledges only after the exact run is the presented navigation target', () => {
    const current = sidebar(terminalResult('event-001'));
    const page: ConversationPage = {
      kind: 'conversation-run',
      projectId: 'project-001',
      taskId: 'task-001',
      taskUuid: 'task-uuid-001',
      runId: 'run-001',
    };
    expect(conversationTerminalResultAcknowledgementTarget(current, page, {
      projectId: 'project-001',
      taskId: 'task-001',
      taskUuid: 'task-uuid-001',
      runId: 'run-001',
    })).toEqual({
      projectId: 'project-001',
      taskId: 'task-001',
      taskUuid: 'task-uuid-001',
      runId: 'run-001',
      eventId: 'event-001',
    });
    expect(conversationTerminalResultAcknowledgementTarget(current, page, {
      projectId: 'project-001',
      taskId: 'task-001',
      taskUuid: 'task-uuid-001',
      runId: 'run-older',
    })).toBeNull();
    expect(conversationTerminalResultAcknowledgementTarget(current, page, {
      projectId: 'project-001',
      taskId: 'task-001',
      taskUuid: 'task-uuid-stale',
      runId: 'run-001',
    })).toBeNull();
  });

  it('uses semantic theme tokens for completed, stopped, and failed dots', () => {
    expect(conversationSidebarTerminalResultDotClass('completed')).toBe('bg-gold-success');
    expect(conversationSidebarTerminalResultDotClass('stopped')).toBe('bg-gold-warning');
    expect(conversationSidebarTerminalResultDotClass('failed')).toBe('bg-gold-danger');
  });
});
