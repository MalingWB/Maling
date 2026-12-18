import type { AcpSessionVm, ConversationRunVm, ConversationTaskRowVm, ConversationWorkspaceVm } from '@/types';
import { runtimeDisplay } from '@/mockData';

const projects = [
  ['default', '码灵客户端', '桌面端'],
  ['release', '发布与交付', '交付'],
  ['design', '交互设计与可用性验证', '设计'],
  ['platform', '基础平台与连接器集成', '平台'],
] as const;
const topics = [
  '梳理 Git 变更', '复核发布清单', '排查任务恢复时的状态差异', '确认测试环境连接',
  '检查键盘导航和焦点顺序', '整理交付手册目录', '验证多工作空间中的同名会话与超长标题在窄侧栏下的展示',
  '回归深色主题', '对比构建产物', '核对工作流依赖', '审阅接口变更', '补充异常恢复案例',
  '检查分页边界', '复查通知状态', '整理验收记录',
];
const modes = ['direct', 'workflow', 'auto'] as const;
const statuses = ['running', 'paused', 'completed'] as const;

export function sidebarPreviewData(now: number) {
  const workspaces: ConversationWorkspaceVm[] = projects.map(([projectId, name]) => ({ projectId, name, workspacePath: `/${projectId}` }));
  const tasks: ConversationTaskRowVm[] = projects.flatMap(([projectId, , prefix], p) => topics.map((topic, i) => {
    const n = i * projects.length + p;
    const runMode = modes[(i + p) % modes.length];
    const status = statuses[(Math.floor(i / modes.length) + p) % statuses.length];
    const startedAt = new Date(now - (n + 1) * 3_600_000).toISOString();
    const run = { runId: `sidebar-run-${n}`, startedAt, updatedAt: startedAt, status,
      outcome: status === 'completed' ? 'success' : null, resumable: status === 'paused' };
    return { projectId, taskId: `sidebar-task-${n}`, taskUuid: `sidebar-instance-${n}`, title: `${prefix} · ${topic}`,
      autoTitle: false, runMode, lastActivityAt: startedAt, latestRun: run, runs: [run], runHistoryStatus: 'ready' as const,
      agentIdentity: runMode === 'direct' ? { agentType: 'claude-acp', displayName: 'Claude', iconKey: 'claude' } : null,
      activity: status === 'running' ? { phase: 'runtime-active', stopping: false } : null,
      pinned: i === 0 && p < 2, pinnedOrder: i === 0 && p < 2 ? p : null };
  }));
  return { workspaces, tasks };
}

export function sidebarPreviewRun(task: ConversationTaskRowVm, template: ConversationRunVm): ConversationRunVm {
  const run = structuredClone(template);
  const summary = task.latestRun!;
  const paused = summary.status === 'paused';
  const active = summary.status === 'running';
  const pauseReason = paused ? 'user-paused' : null;
  const display = runtimeDisplay(summary.status, summary.outcome, true, pauseReason);
  Object.assign(run, { projectId: task.projectId, taskId: task.taskId, taskUuid: task.taskUuid, runId: summary.runId,
    runMode: task.runMode, runStatus: summary.status, runOutcome: summary.outcome, lastActivityAt: task.lastActivityAt,
    agentIdentity: task.agentIdentity, directConfig: task.agentIdentity ? { agentType: task.agentIdentity.agentType } : null,
    connections: [], worktree: null, resumable: summary.resumable, pauseReason, runtimeError: null, runtimeErrorMessage: null });
  const round = run.sessionTree.rounds[0], node = round.nodes[0], leaf = node.attempts[0];
  round.status = node.status = leaf.status = summary.status;
  round.runtimeDisplay = node.runtimeDisplay = leaf.runtimeDisplay = display;
  leaf.startedAt = summary.startedAt;
  leaf.finishedAt = active ? null : summary.updatedAt;
  leaf.outcome = summary.outcome;
  if (leaf.lifecycle) {
    const life = leaf.lifecycle;
    Object.assign(life.runtime, { status: summary.status, active, outcome: summary.outcome, resumable: paused, pauseReason,
      phase: active ? 'runtime-active' : paused ? 'paused' : 'completed', continuable: !active });
    Object.assign(life.acp, { sessionAvailability: 'established', liveTurnActivity: active ? 'running' : 'idle',
      latestTurnStatus: active ? 'none' : paused ? 'cancelled' : 'completed', stopping: false, turnError: null });
    life.runtimeDisplay = display;
    life.displayStatus = display.code;
    life.continueKind = paused ? 'continue-current-attempt' : null;
    life.composer = { mode: active ? 'runtime-active' : 'normal', processingKind: 'responding',
      submitTarget: active ? 'queue-prompt' : 'acp-prompt', lockInput: false, canStop: active };
  }
  const graphNode = run.workflowGraph.nodes.find(n => n.id === node.nodeId);
  if (graphNode) Object.assign(graphNode, { status: summary.status, outcome: summary.outcome, runtimeDisplay: display });
  leaf.sessionId = `${summary.runId}-session`;
  leaf.sessionEstablished = true;
  leaf.workLocation = { kind: 'main' };
  return run;
}

export function sidebarPreviewSession(task: ConversationTaskRowVm, template: AcpSessionVm): AcpSessionVm {
  const run = task.latestRun!;
  const sessionId = `${run.runId}-session`;
  const status = run.status === 'paused' ? 'cancelled' : run.status;
  return { ...structuredClone(template), sessionId, title: task.title, cwd: `/${task.projectId}`,
    provider: task.agentIdentity?.agentType ?? template.provider,
    status, stopReason: status === 'running' ? null : status === 'cancelled' ? 'cancelled' : 'end_turn',
    roundId: 'round-001', nodeId: 'dev', attemptId: 'attempt-001', sessionStartedAt: run.startedAt, sessionUpdatedAt: run.updatedAt,
    events: [
      { id: `${sessionId}-request`, seq: 1, timestamp: run.startedAt, kind: 'userTextDelta', content: task.title, raw: {} },
      { id: `${sessionId}-reply`, seq: 2, timestamp: run.updatedAt, kind: 'textDelta', content:
        status === 'running' ? '正在核对检查项。' : status === 'cancelled' ? '已暂停，待确认后继续。' : '检查完成，已整理验收记录。', raw: {} },
    ],
    eventPage: { loadedCount: 2, total: 2, oldestSeq: 1, newestSeq: 2, hasOlder: false, hasNewer: false },
    turnError: null, diagnostics: { ...template.diagnostics, eventCount: 2, errorCount: 0, lastError: null, lastErrorTimestamp: null } };
}
