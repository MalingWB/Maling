/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const apiMocks = vi.hoisted(() => ({
  stopActiveSession: vi.fn(),
  reenterAcpSession: vi.fn(async () => ({ changed: false, historyOnly: false, maintenancePending: false })),
}));

vi.mock('@/api', async () => {
  const actual = await vi.importActual<typeof import('@/api')>('@/api');
  return { ...actual, ...apiMocks };
});

vi.mock('@/components/prompt-kit/markdown', () => ({
  Markdown: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

import { ACPChatDialog } from '@/components/acp/ACPChatDialog';
import { ReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { TooltipProvider } from '@/components/ui/tooltip';
import {
  deriveAcpRuntimeComposerState,
  routesAcpStopToBackgroundControl,
  type AcpRuntimeComposerStateInput,
} from '@/lib/acp-runtime-composer-state';
import { RightWorkspaceProvider } from '@/components/workspace/right-workspace-context';
import type {
  AcpSessionVm,
  ConversationAttemptLifecycleVm,
  DirectBackgroundControl,
} from '@/types';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function TestProviders({ children }: { children: React.ReactNode }) {
  return React.createElement(
    RightWorkspaceProvider,
    null,
    React.createElement(TooltipProvider, null, children),
  );
}

/**
 * A Direct session whose last turn already ended: the pending question is
 * session-owned (no turnId) and background activity keeps the stop window
 * open. Stop must route to the background control path.
 */
function idleDirectLifecycleWithBackground(
  backgroundControl?: DirectBackgroundControl,
): ConversationAttemptLifecycleVm {
  return {
    runtime: {
      status: 'idle',
      outcome: null,
      pauseReason: null,
      resumable: false,
      current: true,
      active: false,
      continuable: false,
      phase: 'idle',
    },
    control: { mode: 'non-runtime-controlled' },
    acp: {
      sessionAvailability: 'established',
      turnId: 'turn-settled',
      liveTurnActivity: 'idle',
      latestTurnStatus: 'completed',
      stopping: false,
    },
    displayStatus: 'idle',
    runtimeDisplay: {
      code: 'idle',
      tone: 'neutral',
      icon: 'dot',
      terminal: false,
      resumable: false,
      reasonCode: null,
      blockingError: false,
    },
    continueKind: null,
    composer: {
      mode: 'normal',
      submitTarget: 'acp-prompt',
      processingKind: 'processing',
      statusKey: null,
      canStop: false,
      lockInput: false,
      backgroundControl,
    },
    promptQueue: {
      revision: 0,
      items: [],
      maxItems: 10,
    },
  };
}

function sessionWithPendingBackgroundQuestion(id: string): AcpSessionVm {
  return {
    branchId: 'root',
    parentBranchId: null,
    readOnly: false,
    branchExecution: null,
    sessionId: id,
    title: 'Background question',
    roundId: 'round-1',
    nodeId: 'node-1',
    attemptId: 'attempt-1',
    provider: 'test',
    status: 'running',
    restored: false,
    events: [],
    eventPage: {
      loadedCount: 0,
      total: 0,
      oldestSeq: null,
      newestSeq: null,
      hasOlder: false,
      hasNewer: false,
      oldestCursor: null,
      newestCursor: null,
    },
    timelineProjection: { agents: [], todoEntries: [] },
    pendingInteractions: [{
      kind: 'elicitation',
      interactionId: 'elicit-background',
      sessionId: id,
      turnId: null,
      promptEventId: null,
      message: '接下来想做什么？',
      toolCallId: 'ask-tool',
      requestedSchema: { type: 'object' },
      raw: {},
    }],
    diagnostics: { rawFrameCount: 0, eventCount: 0, errorCount: 0 },
  };
}

beforeEach(() => {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  apiMocks.stopActiveSession.mockReset().mockResolvedValue({
    status: 'accepted',
    kind: 'background-cancel-requested',
  });
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => (
    window.setTimeout(() => callback(performance.now()), 0)
  ));
  vi.stubGlobal('cancelAnimationFrame', (frameId: number) => window.clearTimeout(frameId));
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.body.replaceChildren();
});

describe('routesAcpStopToBackgroundControl', () => {
  const backgroundControl: DirectBackgroundControl = {
    sessionId: 'session-pure',
    connectionGeneration: 3,
    activeTools: 1,
    expiresAtMs: Date.now() + 60_000,
  };
  const composerFor = (local: Partial<AcpRuntimeComposerStateInput>) => deriveAcpRuntimeComposerState({
    lifecycle: idleDirectLifecycleWithBackground(backgroundControl),
    promptQueueEnabled: true,
    workflowValid: true,
    prompt: '',
    waitingForUserInteraction: false,
    sending: false,
    awaitingResponse: false,
    waitingForOptimisticPrompt: false,
    localTurnId: null,
    cancelling: false,
    stopCommandPending: false,
    turnAccepted: false,
    hasResponseAfterTurn: false,
    hasTimelineItems: true,
    hasEffectiveEvents: true,
    timelineProcessingKind: 'processing',
    ...local,
  });

  it('routes to the background path when no turn is owned locally or by the backend', () => {
    expect(routesAcpStopToBackgroundControl(composerFor({ waitingForUserInteraction: true }), backgroundControl)).toBe(true);
    expect(routesAcpStopToBackgroundControl(composerFor({}), null)).toBe(false);
  });

  it.each([
    ['sending', { sending: true }],
    ['optimistic prompt', { waitingForOptimisticPrompt: true }],
    ['awaiting response', { awaitingResponse: true, turnAccepted: true }],
  ] as const)('keeps a locally submitted turn (%s) on the foreground path', (_label, local) => {
    const composer = composerFor({ localTurnId: 'turn-new', ...local });
    expect(routesAcpStopToBackgroundControl(composer, backgroundControl)).toBe(false);
  });
});

describe('ACP stop routing for session-owned interactions', () => {
  it.each([false, true])('routes Stop through background control while a question is pending (damaged history: %s)', async (damaged) => {
    const backgroundControl: DirectBackgroundControl = {
      sessionId: 'session-bg',
      connectionGeneration: 12,
      activeTools: 1,
      expiresAtMs: Date.now() + 60_000,
    };
    const session = sessionWithPendingBackgroundQuestion('session-bg');
    if (damaged) markHistoryDamaged(session);
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    await act(async () => {
      root.render(
        <TestProviders>
          <ACPChatDialog
            session={session}
            projectId="project-1"
            taskId="task-1"
            runId="run-1"
            roundId={session.roundId}
            nodeId={session.nodeId}
            attemptId={session.attemptId}
            runtimeComposerContext={{
              isOrchestrated: false,
              lifecycle: idleDirectLifecycleWithBackground(backgroundControl),
              promptQueueEnabled: true,
              workflowValid: true,
            }}
            showSystemPromptAction={false}
            showRawFramesAction={false}
            usageCompact
          />
        </TestProviders>,
      );
    });
    try {
      if (damaged) expect(container.querySelector('textarea, [data-acp-send]')).toBeNull();
      const stop = container.querySelector('svg.lucide-circle-stop')?.closest('button');
      expect(stop).toBeTruthy();
      await act(async () => {
        stop!.click();
        await new Promise((resolve) => window.setTimeout(resolve, 0));
      });

      expect(apiMocks.stopActiveSession).toHaveBeenCalledTimes(1);
      const args = apiMocks.stopActiveSession.mock.calls[0]!;
      expect(args[9]).toEqual(backgroundControl);
      expect(args[10]).toBe('turn-settled');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it.each([false, true])('routes Stop through the foreground path while a turn is active (damaged history: %s)', async (damaged) => {
    const backgroundControl: DirectBackgroundControl = {
      sessionId: 'session-fg',
      connectionGeneration: 12,
      activeTools: 1,
      expiresAtMs: Date.now() + 60_000,
    };
    const session = sessionWithPendingBackgroundQuestion('session-fg');
    if (damaged) markHistoryDamaged(session);
    const lifecycle = idleDirectLifecycleWithBackground(backgroundControl);
    lifecycle.acp = {
      ...lifecycle.acp,
      turnId: 'turn-active',
      liveTurnActivity: 'running',
      latestTurnStatus: 'none',
    };
    let completeStop!: (result: unknown) => void;
    apiMocks.stopActiveSession.mockReturnValue(new Promise(resolve => { completeStop = resolve; }));
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    await act(async () => {
      root.render(
        <TestProviders>
          <ACPChatDialog
            session={session}
            projectId="project-1"
            taskId="task-1"
            runId="run-1"
            roundId={session.roundId}
            nodeId={session.nodeId}
            attemptId={session.attemptId}
            runtimeComposerContext={{
              isOrchestrated: false,
              lifecycle,
              promptQueueEnabled: true,
              workflowValid: true,
            }}
            showSystemPromptAction={false}
            showRawFramesAction={false}
            usageCompact
          />
        </TestProviders>,
      );
    });
    try {
      if (damaged) expect(container.querySelector('textarea, [data-acp-send]')).toBeNull();
      const stop = container.querySelector('svg.lucide-circle-stop')?.closest('button');
      expect(stop).toBeTruthy();
      await act(async () => stop!.click());
      expect(stop?.disabled).toBe(true);
      await act(async () => stop!.click());
      expect(apiMocks.stopActiveSession).toHaveBeenCalledTimes(1);
      const args = apiMocks.stopActiveSession.mock.calls[0]!;
      expect(args[9]).toBeUndefined();
      await act(async () => completeStop({
        status: 'accepted',
        lifecycle: idleDirectLifecycleWithBackground(),
      }));
      expect(container.contains(stop!)).toBe(false);
      if (damaged) expect(container.querySelector('[data-acp-history-diagnostic]')).not.toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });

  it.each(['projects', 'turns'])('discards a late Stop response after switching %s with the same local IDs', async change => {
    const session = sessionWithPendingBackgroundQuestion('shared-id');
    markHistoryDamaged(session);
    const { roundId, nodeId, attemptId } = session;
    if (!roundId || !nodeId || !attemptId) throw new Error('Expected a complete ACP attempt locator');
    const active = idleDirectLifecycleWithBackground();
    active.acp = { ...active.acp, turnId: 't', operationId: 'op', revision: 12, liveTurnActivity: 'running', latestTurnStatus: 'none' };
    let finish!: (value: unknown) => void;
    apiMocks.stopActiveSession.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const updated = vi.fn();
    const render = (projectId: string, lifecycle = active) => <TestProviders>
      <ACPChatDialog
        session={session} projectId={projectId} taskId="task" taskUuid={projectId} runId="run"
        roundId={roundId} nodeId={nodeId} attemptId={attemptId}
        onLifecycleSnapshot={updated}
        runtimeComposerContext={{ isOrchestrated: false, lifecycle, workflowValid: true }}
        showSystemPromptAction={false} showRawFramesAction={false} usageCompact
      />
    </TestProviders>;
    try {
      await act(async () => root.render(render('first')));
      await act(async () => container.querySelector('svg.lucide-circle-stop')!.closest('button')!.click());
      const next = { ...active, acp: { ...active.acp, turnId: 't2', operationId: 'op2', revision: 14 } };
      await act(async () => root.render(change === 'projects' ? render('second') : render('first', next)));
      const closed = idleDirectLifecycleWithBackground();
      closed.acp = { ...closed.acp, turnId: 't', operationId: 'op', revision: 13 };
      await act(async () => finish({ status: 'accepted', lifecycle: closed }));
      expect(updated).not.toHaveBeenCalled();
      expect(container.querySelector('svg.lucide-circle-stop')?.closest('button')?.disabled).toBe(false);
    } finally { await act(async () => root.unmount()); }
  });

  it.each(['idle', 'Agent branch', 'read-only panel', 'read-only demo'])('keeps Stop hidden in a damaged %s view', async (mode) => {
    apiMocks.reenterAcpSession.mockClear();
    const session = sessionWithPendingBackgroundQuestion(`session-${mode}`);
    markHistoryDamaged(session);
    const lifecycle = idleDirectLifecycleWithBackground();
    if (mode !== 'idle') {
      lifecycle.acp.liveTurnActivity = 'running';
      lifecycle.acp.latestTurnStatus = 'none';
    }
    if (mode === 'Agent branch') session.branchId = 'agent-1';
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <ReadOnlyExperience.Provider value={mode === 'read-only demo'}>
            <TestProviders>
              <ACPChatDialog
                session={session}
                projectId="project-1"
                taskId="task-1"
                runId="run-1"
                roundId={session.roundId}
                nodeId={session.nodeId}
                attemptId={session.attemptId}
                readOnly={mode === 'read-only panel'}
                runtimeComposerContext={{ isOrchestrated: false, lifecycle, workflowValid: true }}
              />
            </TestProviders>
          </ReadOnlyExperience.Provider>,
        );
      });
      expect(container.querySelector('[data-acp-history-diagnostic]')).not.toBeNull();
      expect(container.querySelector('textarea, [data-acp-send], svg.lucide-circle-stop')).toBeNull();
      if (mode === 'read-only demo') {
        expect(container.querySelector('[data-acp-inspect]')).toBeNull();
        expect(apiMocks.reenterAcpSession).not.toHaveBeenCalled();
      }
    } finally {
      await act(async () => root.unmount());
    }
  });
});

function markHistoryDamaged(session: AcpSessionVm) {
  session.readOnly = true;
  session.eventPage.diagnostic = { code: 'acp.timeline-record-corrupt', offset: 4321, count: 1 };
}
