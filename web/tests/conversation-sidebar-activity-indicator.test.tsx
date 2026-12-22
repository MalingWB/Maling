/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));

vi.mock('@/components/ui/scroll-area', () => ({
  ScrollArea: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

import { ConversationSidebar } from '@/components/conversation/ConversationSidebar';
import { applyConversationTaskSnapshot } from '@/lib/conversation-task-state';
import { applyConversationRecentTaskPage, applyConversationTaskPage } from '@/lib/conversation-sidebar-loading';
import {
  applyConversationSidebarRunStateUpdate,
  conversationTaskActivityFromLifecycle,
  conversationTaskActivityFromUpdate,
} from '@/lib/conversation-sidebar-activity';
import type {
  ConversationAttemptLifecycleVm,
  ConversationSidebarVm,
  ConversationTaskActivityVm,
  DirectBackgroundControl,
} from '@/types';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const callbacks = {
  onSelect: () => {},
  onNewConversation: () => {},
  onSearch: () => {},
  onPinTask: () => {},
  onUnpinTask: () => {},
  onRenameTask: () => {},
  onDeleteTask: () => {},
  onRetryBootstrap: () => {},
  onRequestWorkspaceTasks: () => {},
  onRequestPinnedTasks: () => {},
  onRequestRecentTasks: () => {},
  onRequestTaskRuns: () => {},
};

function sidebarVm(activity: ConversationTaskActivityVm | null): ConversationSidebarVm {
  return {
    loadStatus: 'ready',
    workspaces: [{ projectId: 'workspace-a', workspacePath: 'D:\\workspace-a', name: 'Workspace A' }],
    pinRefs: [],
    pinnedTasks: [],
    pinnedTaskPage: { status: 'ready', nextCursor: null },
    recentTasks: [],
    recentTaskPage: { status: 'not-loaded', nextCursor: null },
    tasksByWorkspace: {
      'workspace-a': [{
        projectId: 'workspace-a', taskId: 'task-a', taskUuid: 'uuid-a', title: 'Background task', autoTitle: false,
        runMode: 'direct', latestRun: null, runs: [], runHistoryStatus: 'ready', runsNextCursor: null, pinned: false,
        agentIdentity: { agentType: 'claude-acp', displayName: 'Claude', iconKey: 'claude' },
        lastActivityAt: new Date(Date.now() - 3 * 60_000).toISOString(),
        activity,
      }],
    },
    workspaceTaskPages: { 'workspace-a': { status: 'ready', nextCursor: null } },
    lastActiveWorkspaceId: 'workspace-a',
    preferences: { 'workspaces.collapsed': false },
  };
}

const control = (activeTools: number, expiresInMs: number): DirectBackgroundControl => ({
  sessionId: 'session', connectionGeneration: 1, activeTools, expiresAtMs: Date.now() + expiresInMs,
});

function idleLifecycle(backgroundControl: DirectBackgroundControl | null): ConversationAttemptLifecycleVm {
  return {
    runtime: { status: 'completed', resumable: false, current: true, active: false, continuable: true, phase: 'terminal' },
    acp: { sessionAvailability: 'established', liveTurnActivity: 'idle', latestTurnStatus: 'completed', stopping: false },
    composer: { mode: 'normal', submitTarget: 'acp-prompt', processingKind: 'processing', statusKey: null, canStop: false, lockInput: false, backgroundControl },
  } as unknown as ConversationAttemptLifecycleVm;
}

afterEach(() => {
  vi.useRealTimers();
  document.body.replaceChildren();
});

describe('conversation sidebar activity indicator', () => {
  it.each([false, true])('compares live changes within the new run across delayed pages (pause=%s)', async pause => {
    const vm = sidebarVm(null);
    const task = vm.tasksByWorkspace['workspace-a'][0];
    const { projectId, taskId, taskUuid } = task;
    task.runMode = 'workflow';
    task.agentIdentity = undefined;
    task.latestRun = { runId: 'old', status: 'running', startedAt: '80Z', updatedAt: '90Z', resumable: false };
    vm.pinRefs = [{ projectId, taskId }];
    vm.pinnedTasks = [{ ...task, pinned: true }];
    vm.recentTasks = [{ ...task, workspaceName: 'Workspace A' }];
    const event = { projectId, taskId, taskUuid, roundId: 'round', nodeId: 'node', attemptId: 'attempt' };
    const baseline = applyConversationSidebarRunStateUpdate(vm, {
      ...event, runId: 'old', status: 'completed', eventKind: 'run-completed',
    });
    const run = { runId: 'new', startedAt: '200Z', updatedAt: '210Z', status: pause ? 'running' : 'paused', resumable: false };
    let current = applyConversationTaskPage(baseline, { projectId, tasks: [{ ...task, latestRun: run }], errors: [] }, false, baseline);
    if (pause) current = applyConversationSidebarRunStateUpdate(current, {
      ...event, runId: run.runId, status: 'paused', eventKind: 'run-paused',
    });
    const next = applyConversationRecentTaskPage(current, {
      tasks: [{ ...task, workspaceName: 'Workspace A', latestRun: { ...run, status: 'running', updatedAt: '230Z' } }], errors: [],
    }, false, baseline);
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    try {
      await act(async () => root.render(<ConversationSidebar {...callbacks} vm={next} active={{ kind: 'conversation-home' }} />));
      const dots = [...container.querySelectorAll('[data-task-status-project]')];
      expect(dots.length).toBeGreaterThan(0);
      for (const dot of dots) expect(dot.classList.contains('animate-pulse')).toBe(!pause);
      for (const row of [next.tasksByWorkspace[projectId][0], next.pinnedTasks[0], next.recentTasks[0]]) {
        expect(row.latestRun).toMatchObject({ runId: 'new', status: pause ? 'paused' : 'running', updatedAt: '230Z' });
      }
    } finally { await act(async () => root.unmount()); }
  });

  it.each(['task snapshot', 'workspace page'] as const)('settles both visible copies on a paused %s', async source => {
    const vm = sidebarVm({ phase: 'running', stopping: false });
    const task = vm.tasksByWorkspace['workspace-a'][0];
    task.latestRun = { runId: 'run-1', status: 'paused', resumable: true, updatedAt: 'now', startedAt: 'then' };
    vm.recentTasks = [{ ...task, workspaceName: 'Workspace A' }];
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    const render = (sidebar: ConversationSidebarVm) => act(async () => root.render(
      <ConversationSidebar {...callbacks} vm={sidebar} active={{ kind: 'conversation-home' }} />,
    ));
    const spinners = () => [...container.querySelectorAll('[data-acp-processing-spinner]')]
      .map(spinner => spinner.closest('[data-conversation-task-row]')?.getAttribute('data-conversation-task-row'));
    try {
      await render(vm);
      expect(spinners()).toEqual(['workspace', 'recent']);
      const idle = { ...task, activity: null };
      await render(source === 'task snapshot' ? applyConversationTaskSnapshot(vm, idle)
        : applyConversationTaskPage(vm, { projectId: task.projectId, tasks: [idle], errors: [] }, false));
      expect(spinners()).toEqual([]);
    } finally { await act(async () => root.unmount()); }
  });
  it('projects a busy background into task activity even when the prompt turn is idle', () => {
    const busy = control(1, 10_000);
    const activity = conversationTaskActivityFromLifecycle(idleLifecycle(busy));
    expect(activity).toEqual({ phase: 'background', stopping: false, backgroundControl: busy });
    expect(conversationTaskActivityFromLifecycle(idleLifecycle(null))).toBeNull();
    // The idle prompt lifecycle no longer clears a busy background sample.
    expect(conversationTaskActivityFromUpdate({ lifecycle: idleLifecycle(busy), activity } as never)).toEqual(activity);
    expect(conversationTaskActivityFromUpdate({ lifecycle: idleLifecycle(null), activity } as never)).toBeNull();
  });

  it('never lets a stale prompt-phase sample outlive an idle prompt lifecycle', () => {
    // task-150: a fragment after the cancel result left background facts while the
    // task-wide sample was captured before the prompt control was released.
    const stale: ConversationTaskActivityVm = { phase: 'running', stopping: false };
    const busy = control(0, 10_000);
    expect(conversationTaskActivityFromUpdate({ lifecycle: idleLifecycle(busy), activity: stale } as never))
      .toEqual({ phase: 'background', stopping: false, backgroundControl: busy });
    expect(conversationTaskActivityFromUpdate({ lifecycle: idleLifecycle(null), activity: stale } as never)).toBeNull();
  });

  it('replaces the relative time with a running spinner while active and restores it afterwards', async () => {
    vi.useFakeTimers();
    const container = document.createElement('div'); document.body.append(container);
    const root = createRoot(container);
    const render = (activity: ConversationTaskActivityVm | null) => act(async () => root.render(
      <ConversationSidebar {...callbacks} vm={sidebarVm(activity)} active={{ kind: 'conversation-home' }} />,
    ));
    const spinner = () => container.querySelector('[role="status"][aria-label="status.running"] [data-acp-processing-spinner]');
    const time = () => container.textContent?.includes('3m') ?? false;
    try {
      await render({ phase: 'running', stopping: false });
      expect(spinner()).not.toBeNull();
      expect(time()).toBe(false);

      await render({ phase: 'background', stopping: false, backgroundControl: control(0, 10_000) });
      expect(spinner()).not.toBeNull();
      await act(async () => vi.advanceTimersByTime(10_001));
      expect(spinner()).toBeNull();
      expect(time()).toBe(true);

      await render(null);
      expect(spinner()).toBeNull();
      expect(time()).toBe(true);
    } finally {
      await act(async () => root.unmount());
    }
  });
});
