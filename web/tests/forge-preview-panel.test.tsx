/** @vitest-environment jsdom */

import React, { act, useMemo } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const forgeGetSpecMock = vi.fn();
const confirmGeneration = vi.fn();
const reviewDependencies = vi.fn();
const setStageFailure = vi.fn();
const setGroupFailure = vi.fn();
const forgeCompileMock = vi.fn();
const recordAnswers = vi.fn();
const reviewAnswerDefinition = vi.fn();
const forgeStartTrialMock = vi.fn();
let settledListener: ((event: ForgeTurnSettledEventVm) => void) | null = null;
const subscribeSettled = vi.fn(async (listener: (event: ForgeTurnSettledEventVm) => void) => {
  settledListener = listener;
  return () => { if (settledListener === listener) settledListener = null; };
});
const graphViewRender = vi.hoisted(() => ({ count: 0 }));

vi.mock('../src/api', async () => {
  // 宿主面板(ConversationRunWorkspaceResourcePanel)还用到其余 API:保留真实模块,只替换铸造相关入口。
  const actual = await vi.importActual<typeof import('../src/api')>('../src/api');
  return {
    ...actual,
    forgeGetSpec: (...args: unknown[]) => forgeGetSpecMock(...args),
    forgeConfirmGeneration: (...args: unknown[]) => confirmGeneration(...args),
    forgeReviewDependencies: (...args: unknown[]) => reviewDependencies(...args),
    forgeReviewAnswerDefinition: (...args: unknown[]) => reviewAnswerDefinition(...args),
    forgeRecordAnswers: (...args: unknown[]) => recordAnswers(...args),
    forgeSetStageFailure: (...args: unknown[]) => setStageFailure(...args),
    forgeSetGroupFailure: (...args: unknown[]) => setGroupFailure(...args),
    forgeCompile: (...args: unknown[]) => forgeCompileMock(...args),
    forgeStartTrial: (...args: unknown[]) => forgeStartTrialMock(...args),
    forgeLaunchTrial: async () => ({ id: 'fixture-run' }),
    subscribeForgeTurnSettled: (listener: (event: ForgeTurnSettledEventVm) => void) => subscribeSettled(listener),
  };
});

vi.mock('@/components/GraphView', () => ({
  GraphView: ({graph}: {graph: import('../src/types').GraphVm}) => {
    graphViewRender.count += 1;
    return <div data-testid="graph-view">{graph.nodes.map(n => <span key={n.id} data-blueprint-node={n.id}>{n.label}</span>)}{graph.edges.map((e, i) => <span key={i} data-route={`${e.from}/${e.label}/${e.to}`} />)}</div>;
  },
}));

vi.mock('@/components/acp/ACPChatDialog', () => ({
  RawFrameViewer: () => null,
  SystemPromptPanel: () => null,
}));

import { ForgePreviewPanel } from '@/components/workspace/ForgePreviewPanel';
import { useForgePreviewSession } from '@/components/workspace/forge-preview-session';
import { ConversationRunWorkspaceResourcePanel } from '@/components/workspace/ConversationRunWorkspaceResourcePanel';
import type { ForgePreviewWorkspaceResource } from '@/components/workspace/right-workspace-context';
import type { ForgeTurnSettledEventVm } from '../src/api/client';
import type { AgentRegistryVm, ConversationRunVm, ForgeCompileOutcomeVm, ForgeErrorVm, ForgeSpecVm, ForgeStageVm } from '../src/types';
import '@/i18n';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

// GraphView(@xyflow)依赖 ResizeObserver;jsdom 环境补桩。
class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
if (!('ResizeObserver' in globalThis)) {
  (globalThis as { ResizeObserver?: unknown }).ResizeObserver = ResizeObserverStub;
}

/**
 * 铸造预览 Tab(方案 §5.2)契约:Spec 是会话唯一事实源,Tab 是其只读投影——存档为空
 * 显示空态引导;有 Spec 时阶段四要素与未收敛项必须完整可见(角色/产物形态/成功条件/
 * 失败策略);编译未通过时由这里驱动自动修正回路。
 */
const resource: ForgePreviewWorkspaceResource = {
  kind: 'forge-preview',
  key: 'forge-preview:project-a:task-001:uuid-original',
  scopeKey: 'conversation:project-a:task-001:run-1',
  title: '铸造预览',
  attention: false,
  projectId: 'project-a',
  taskId: 'task-001',
  taskUuid: 'uuid-original',
};

const trialOwner = { taskId: resource.taskId, taskUuid: resource.taskUuid, draftRevision: 1 };

const stage: ForgeStageVm = {
  id: 's1',
  role: 'dev',
  goal: '<输入>需求\n<产出>代码\n<边界>不做部署\n<验收>测试通过',
  artifact: 'code',
  outputKind: 'json',
  schemaHint: { ok: 'boolean' },
  successCondition: '$.ok == true',
  onFailure: 'retry',
  manualCheck: false,
};

const sampleSpec: ForgeSpecVm = {
  specVersion: '0.1',
  // Every archived preview carries the revision it was read at (answers are recorded against it).
  revision: 1,
  name: '登录功能流水线',
  intent: '实现登录并验证',
  sourceSkills: [],
  workflows: [
    {
      name: '登录功能流水线',
      stages: [
        stage,
        {
          id: 's2',
          role: { custom: { profileName: '联调' } },
          goal: '<输入>接口\n<产出>联调报告\n<边界>不改代码\n<验收>报告齐全',
          outputKind: 'none',
          onFailure: 'manual-check',
          manualCheck: true,
        },
      ],
    },
  ],
  openQuestions: ['失败后是否自动开新轮?'],
};
const converged: ForgeSpecVm = { ...sampleSpec, openQuestions: [] };

const templates = { version: '0.1', lastUsedTemplateId: 'wf-1', lastCreatedWorkflow: null, templates: [] };
const trial = { templateId: 'wf-1', revision: 'review-A', group: null };
const savedCreated: ForgeCompileOutcomeVm = { status: 'saved', trial, templateIds: ['wf-1'], createdCount: 1, updatedCount: 0, templates };
const savedUpdated: ForgeCompileOutcomeVm = { status: 'saved', trial, templateIds: ['wf-1'], createdCount: 0, updatedCount: 1, templates };

const missingBoundary = { code: 'forge/missing-goal-element', context: { stage: 's1', element: 'boundary' } };
const repairable = (
  attempt: number,
  errors: ForgeErrorVm[] = [missingBoundary],
): Extract<ForgeCompileOutcomeVm, { status: 'repairable' }> => ({
  status: 'repairable',
  errors,
  repairPrompt: `编译未通过，正在修正 ${attempt}/3\n\n<hidden data-gold-band-hidden="true" title="Forge Spec 修正">修复要求</hidden>`,
});

const settled = (outcome: 'completed' | 'cancelled' | 'failed', specUpdated: boolean, promptId: string | null = null): ForgeTurnSettledEventVm => ({
  projectId: 'project-a',
  taskId: 'task-001',
  taskUuid: 'uuid-original',
  runId: 'run-1',
  roundId: 'round-1',
  nodeId: 'node-1',
  attemptId: 'attempt-1',
  promptId,
  outcome,
  specUpdated,
});

/** 等待条件成立：每轮让已排队的微任务与 effect 跑完。 */
async function until(condition: () => boolean, rounds = 20) {
  for (let round = 0; round < rounds; round += 1) {
    if (condition()) return;
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
  if (!condition()) throw new Error('condition not reached');
}

const button = (host: HTMLElement, text: string) =>
  [...host.querySelectorAll('button')].find((candidate) => candidate.textContent?.includes(text));

describe('ForgePreviewPanel', () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
    forgeGetSpecMock.mockReset();
    forgeCompileMock.mockReset();
    // Mirrors the backend: decided questions leave the open list and come back as decisions.
    recordAnswers.mockReset();
    reviewAnswerDefinition.mockReset();
    recordAnswers.mockImplementation(async (_projectId: string, _taskId: string, _taskUuid: string, revision: number, answers: Array<{ question: string; answer: string }>) => {
      const current: ForgeSpecVm = await forgeGetSpecMock();
      const decided = new Set(answers.map((answer) => answer.question));
      return {
        ...current,
        revision: revision + 1,
        openQuestions: (current.openQuestions ?? []).filter((item) => !decided.has(typeof item === 'string' ? item : item.question)),
        answeredQuestions: [...(current.answeredQuestions ?? []), ...answers],
      };
    });
    forgeStartTrialMock.mockReset();
    confirmGeneration.mockReset();
    reviewDependencies.mockReset();
    setStageFailure.mockReset();
    subscribeSettled.mockReset();
    settledListener = null;
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  it('shows expression and schema path errors on their own stages without sending or saving', async () => {
    const stages = [{ ...stage, id: 'quantity', successCondition: '$.ok =~ true' }, { ...stage, id: 'date', successCondition: '$.missing == true' }];
    forgeGetSpecMock.mockResolvedValue({ ...converged, revision: 7, workflows: [{ name: 'Checks', stages }],
      diagnostics: [{ code: 'forge/invalid-success-expression', context: { stage: 'quantity' } },
        { code: 'forge/unknown-success-path', context: { stage: 'date' } }], draftRepairPrompt: '修正草稿' });
    const send = vi.fn();
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
    expect(host.querySelector('[data-forge-stage-card="quantity"] [data-forge-diagnostic]')?.textContent).toContain('成功条件不是有效的比较表达式');
    expect(host.querySelector('[data-forge-stage-card="date"] [data-forge-diagnostic]')?.textContent).toContain('成功条件引用了产物结构中未声明的路径');
    expect(host.querySelector('[data-forge-save]')).toBeNull();
    expect(forgeCompileMock).not.toHaveBeenCalled();
    expect(send).not.toHaveBeenCalled();
  });

  it('repairs draft diagnostics once on request and only rechecks the matching turn', async () => {
    const checks = ['quantity', 'date'].map(id => ({ ...stage, id, successCondition: undefined }));
    const draft = { ...converged, revision: 7, workflows: [{ name: 'Checks', stages: checks }],
      diagnostics: checks.map(s => ({ code: 'forge/missing-success-condition', context: { stage: s.id } })),
      draftRepairPrompt: '请修正 quantity 和 date 的草稿。' };
    forgeGetSpecMock.mockResolvedValue(draft);
    const send = vi.fn().mockResolvedValue('accepted');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
    expect(host.querySelectorAll('[data-forge-stage-card] [data-forge-diagnostic]')).toHaveLength(2);
    const repair = () => host.querySelector<HTMLButtonElement>('[data-forge-repair-draft]');
    expect(send).not.toHaveBeenCalled();
    expect(host.querySelector('[data-forge-save]')).toBeNull();
    await act(async () => { repair()!.click(); repair()!.click(); });
    expect(send).toHaveBeenCalledExactlyOnceWith(draft.draftRepairPrompt, expect.any(String));
    await act(async () => settledListener!(settled('completed', true, 'unrelated')));
    expect(repair()!.disabled).toBe(true);
    const done = settled('completed', true, send.mock.calls[0][1]);
    forgeGetSpecMock.mockResolvedValue({ ...draft, revision: 8, diagnostics: [], draftRepairPrompt: undefined });
    await act(async () => { settledListener!(done); settledListener!(done); });
    expect(host.querySelector('[data-forge-save]')).not.toBeNull();
    expect(repair()).toBeNull();
    expect(forgeCompileMock).not.toHaveBeenCalled();
    expect(send).toHaveBeenCalledTimes(1);
  });

  it('hands an unconfirmed draft repair back without publishing or leaving the draft locked', async () => {
    forgeGetSpecMock.mockResolvedValue({ ...converged, revision: 7,
      diagnostics: [{ code: 'forge/missing-success-condition', context: { stage: 'quantity' } }], draftRepairPrompt: '修正草稿' });
    const send = vi.fn().mockResolvedValue('accepted');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
    const repair = () => host.querySelector<HTMLButtonElement>('[data-forge-repair-draft]')!;
    await act(async () => repair().click());
    expect(repair().disabled).toBe(true);
    await act(async () => settledListener!({ ...settled('completed', false), promptId: null, error: { code: 'forge/turn-unconfirmed', detail: '' } }));
    expect(host.querySelector('[data-forge-delta-notice]')).not.toBeNull();
    expect(repair().disabled).toBe(false);
    expect(send).toHaveBeenCalledTimes(1);
    expect(forgeCompileMock).not.toHaveBeenCalled();
  });

  it('shows the proposal before decisions and lets the footer reveal materials without approving them', async () => {
    const candidate = { id: 'render', kind: 'script', name: 'am.mjs', source: 'report', status: 'available', digest: 'f'.repeat(64), via: ['report', 'clean', 'config'] };
    const plan = { ...converged, revision: 4, workflows: [], consensus: '1. 核对数量\n2. 输出报告', openQuestions: ['允许差异报告？'],
      dependencyCandidates: [candidate], dependencyPlan: [{ candidateId: 'render', action: 'retain', stageId: 'render-page', purpose: '生成报告', usage: 'required' }] };
    forgeGetSpecMock.mockResolvedValue(plan);
    const send = vi.fn();
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
    const order = [...host.querySelectorAll('[data-forge-plan], [data-forge-open-questions], [data-forge-dependencies]')];
    expect(order.map(el => el.getAttributeNames().find(name => name.startsWith('data-forge-')))).toEqual(['data-forge-plan', 'data-forge-open-questions', 'data-forge-dependencies']);
    expect(order[0].querySelectorAll('ol li')).toHaveLength(2);
    expect(host.querySelector('[data-dependency-candidate]')).toBeNull();
    expect(host.querySelector('[data-forge-confirm]')?.classList.contains('h-8')).toBe(true);
    const reads = forgeGetSpecMock.mock.calls.length;
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-review-materials]')!.click());
    expect(document.activeElement).toBe(host.querySelector('[data-forge-dependencies] button'));
    expect(forgeGetSpecMock).toHaveBeenCalledTimes(reads);
    expect(host.textContent).toContain('am.mjs');
    expect(host.textContent).not.toContain(candidate.digest);
    await act(async () => host.querySelector<HTMLButtonElement>('[data-dependency-details]')!.click());
    expect(host.textContent).toContain(candidate.digest);
    expect(host.textContent).not.toContain('report → clean → config');
    expect(host.querySelector<HTMLButtonElement>('[data-forge-confirm]')!.disabled).toBe(true);
    expect(send).not.toHaveBeenCalled();
  });

  it('prefills the chosen question, including one without a recommendation, without adopting or generating', async () => {
    const second = 'Markdown 可以作为最终交付吗？';
    const plan = { ...converged, revision: 4, workflows: [], consensus: 'Review', openQuestions: [
      { question: '件数不符怎么办？', recommendation: '出差异报告。' }, { question: second },
    ] };
    forgeGetSpecMock.mockResolvedValue(plan);
    const send = vi.fn();
    const prefill = vi.fn().mockReturnValue('prefilled');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} onPrefillPrompt={prefill} />));
    const actions = host.querySelectorAll<HTMLButtonElement>('[data-forge-custom-answer]');
    expect(actions).toHaveLength(2);
    await act(async () => actions[1].click());
    expect(prefill).toHaveBeenCalledExactlyOnceWith(expect.stringContaining(second));
    expect(prefill.mock.calls[0][0]).not.toContain('出差异报告');
    expect(host.querySelectorAll('[data-forge-question]')).toHaveLength(2);
    expect(host.querySelector<HTMLButtonElement>('[data-forge-confirm]')!.disabled).toBe(true);
    expect(send).not.toHaveBeenCalled();
    expect(confirmGeneration).not.toHaveBeenCalled();
    prefill.mockReturnValue('unavailable');
    await act(async () => actions[0].click());
    expect(host.querySelector('[data-forge-open-questions] [role="alert"]')).not.toBeNull();
    expect(send).not.toHaveBeenCalled();
  });

  it('requires explicit dependency review even with a complete recommendation', async () => {
    const candidate = { id: 'dep-check', kind: 'script', name: 'verify.ps1', source: 'pack',
      status: 'available', digest: 'a'.repeat(64), via: ['build'] };
    const decision = { candidateId: candidate.id, action: 'retain', stageId: 's1', purpose: 'verify output', usage: 'required' };
    const plan = { ...converged, revision: 4, workflows: [], consensus: 'Verify output',
      dependencyCandidates: [candidate], dependencyPlan: [decision] };
    const send = vi.fn().mockResolvedValue('accepted');
    forgeGetSpecMock.mockResolvedValue(plan);
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
    const confirm = host.querySelector<HTMLButtonElement>('[data-forge-confirm]')!;
    expect(confirm.disabled).toBe(true);
    await act(async () => confirm.click());
    expect(confirmGeneration).not.toHaveBeenCalled();
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-review-materials]')!.click());
    expect(host.textContent).toContain(candidate.name);
    await act(async () => host.querySelector<HTMLButtonElement>('[data-dependency-approve]')!.click());
    expect(confirm.disabled).toBe(false);
    confirmGeneration.mockResolvedValue({ ...plan, revision: 5 });
    await act(async () => { confirm.click(); confirm.click(); });
    expect(confirmGeneration).toHaveBeenCalledExactlyOnceWith(resource.projectId, resource.taskId,
      resource.taskUuid, 4, send.mock.calls[0][1], [decision]);
  });

  it('requires review again after a revision change and never accepts a retained excluded resource', async () => {
    const candidate = { id: 'doc-1', name: 'guide.md', kind: 'document', source: 'plugin', via: ['entry'],
      status: 'available', digest: 'a'.repeat(64) };
    const decision = { candidateId: candidate.id, action: 'retain', stageId: 's1', purpose: 'reference', usage: 'optional' };
    const plan = { ...converged, revision: 3, workflows: [], consensus: 'Review',
      dependencyCandidates: [candidate], dependencyPlan: [decision] };
    forgeGetSpecMock.mockResolvedValueOnce(plan).mockResolvedValueOnce({ ...plan, revision: 4 })
      .mockResolvedValueOnce({ ...plan, revision: 5, dependencyCandidates: [{ ...candidate, status: 'excluded' }] });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={vi.fn()} />));
    const confirm = () => host.querySelector<HTMLButtonElement>('[data-forge-confirm]')!;
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-review-materials]')!.click());
    await act(async () => host.querySelector<HTMLButtonElement>('[data-dependency-approve]')!.click());
    expect(confirm().disabled).toBe(false);
    await act(async () => settledListener!(settled('completed', true)));
    expect(confirm().disabled).toBe(true);
    await act(async () => settledListener!(settled('completed', true)));
    expect(host.querySelector('[data-dependency-approve]')).toBeNull();
    expect(confirm().disabled).toBe(true);
    expect(confirmGeneration).not.toHaveBeenCalled();
  });

  it('never attaches a previous dependency plan to a newer definition-only receipt', async () => {
    const candidate = { id: 'checker', name: 'verify', kind: 'cli', status: 'external', source: 'pack', via: [] };
    const decision = { candidateId: candidate.id, action: 'external', stageId: 's1', purpose: 'old plan', usage: 'optional' };
    const before = { ...converged, revision: 7, dependencyCandidates: [candidate], dependencyPlan: [decision] };
    const definition = { ...converged, revision: 9 };
    const latest = { ...definition, dependencyCandidates: [candidate], dependencyPlan: [{ ...decision, purpose: 'new plan' }] };
    forgeGetSpecMock.mockResolvedValueOnce(before).mockRejectedValueOnce({ code: 'workflow-dependency.changed', params: {} }).mockResolvedValueOnce(latest);
    forgeCompileMock.mockResolvedValue({ ...savedCreated, spec: definition });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={vi.fn()} />));
    const click = (selector: string) => act(async () => host.querySelector<HTMLButtonElement>(selector)!.click());
    await click('[data-forge-save]');
    expect(forgeGetSpecMock).toHaveBeenCalledTimes(2);
    expect(host.querySelector('[data-dependency-edit]:not(:disabled)')).toBeNull();
    expect(host.querySelector('[data-forge-saved]')).toBeNull();
    expect(host.querySelector('[data-forge-repair-status]')).toBeNull();
    await click('[role="alert"] button');
    await click('[data-forge-dependencies] button');
    expect(host.textContent).toContain('new plan');
    expect(host.textContent).not.toContain('old plan');
    expect(forgeCompileMock).toHaveBeenCalledTimes(1);
    expect(reviewDependencies).not.toHaveBeenCalled();
  });

  it('waits for the authoritative review after a stage CAS jumps revisions, ignoring a superseded hydration', async () => {
    const candidate = { id: 'checker', name: 'verify', kind: 'cli', status: 'external', source: 'pack', via: [] };
    const binding = { candidateId: candidate.id, action: 'external', stageId: 's1', purpose: 'stale review', usage: 'optional' };
    const steps = [{ ...stage, onFailure: { goto: 's2' } }, converged.workflows![0].stages[1]];
    const definition = { ...converged, workflows: [{ ...converged.workflows![0], stages: steps }] };
    const before = { ...definition, revision: 7, dependencyCandidates: [candidate], dependencyPlan: [binding] };
    const latest = { ...before, revision: 10, dependencyPlan: [{ ...binding, purpose: 'latest review' }] };
    let finish!: (next: typeof before) => void;
    forgeGetSpecMock.mockResolvedValueOnce(before).mockReturnValueOnce(new Promise(resolve => { finish = resolve; })).mockResolvedValueOnce(latest);
    setStageFailure.mockResolvedValue({ ...definition, revision: 9 });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    const click = (selector: string) => act(async () => host.querySelector<HTMLButtonElement>(selector)!.click());
    await click('[data-forge-stage-failure="s1"] [role="checkbox"]');
    expect(setStageFailure).toHaveBeenCalledTimes(1);
    expect(forgeGetSpecMock).toHaveBeenCalledTimes(2);
    expect(host.querySelector('[data-forge-dependency-refresh]')).not.toBeNull();
    expect(host.querySelector('[data-forge-save]:not(:disabled)')).toBeNull();
    expect(host.querySelector('[data-dependency-edit]:not(:disabled)')).toBeNull();
    await act(async () => settledListener!(settled('completed', true)));
    await act(async () => finish({ ...before, revision: 9 }));
    await click('[data-forge-dependencies] button');
    expect(host.textContent).toContain('latest review');
    expect(host.textContent).not.toContain('stale review');
    expect(host.querySelector('[data-forge-dependency-refresh]')).toBeNull();
  });

  it('applies a changed dependency through the reviewed revision before compiling the returned definition', async () => {
    const candidate = { id: 'dep-check', kind: 'cli', name: 'verify', source: 'pack', status: 'external', via: ['build'] };
    const decision = { candidateId: candidate.id, action: 'external', stageId: 's1', purpose: 'verify output', usage: 'optional' };
    const plan = { ...converged, revision: 7, dependencyCandidates: [candidate], dependencyPlan: [decision] };
    const revised = { ...decision, usage: 'required' };
    const item = { id: candidate.id, kind: 'cli', name: candidate.name, purpose: revised.purpose, usage: revised.usage };
    const updated = { ...converged, revision: 8, workflows: [{ ...converged.workflows![0], stages: [{ ...stage, dependencies: [item] }] }] };
    const preview = { ...updated, dependencyCandidates: [candidate], dependencyPlan: [revised] };
    forgeGetSpecMock.mockResolvedValueOnce(plan).mockResolvedValueOnce({ ...preview, revision: 9 });
    forgeCompileMock.mockResolvedValueOnce({ ...savedCreated, spec: { ...updated, revision: 9 } });
    let finish!: (response: typeof preview) => void;
    reviewDependencies.mockRejectedValueOnce({ code: 'workflow-dependency.changed', params: {} })
      .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    const click = (selector: string) => act(async () => host.querySelector<HTMLButtonElement>(selector)!.click());
    const save = () => host.querySelector<HTMLButtonElement>('[data-forge-save]')!;
    await click('[data-forge-dependencies] button');
    await click('[data-dependency-edit]');
    expect(save().disabled).toBe(true);
    await click('[data-dependency-required]');
    await click('[data-dependency-approve]');
    await click('[data-dependency-apply]');
    expect(host.querySelector('[role="alert"]')).not.toBeNull();
    const apply = host.querySelector<HTMLButtonElement>('[data-dependency-apply]')!;
    await act(async () => { apply.click(); apply.click(); });
    expect(reviewDependencies).toHaveBeenCalledTimes(2);
    expect(reviewDependencies).toHaveBeenLastCalledWith(resource.projectId, resource.taskId, resource.taskUuid, 7, [revised]);
    expect(apply.disabled).toBe(true);
    expect(apply.querySelector('.animate-spin')).not.toBeNull();
    expect(forgeCompileMock).not.toHaveBeenCalled();
    await act(async () => finish(preview));
    expect(save().disabled).toBe(false);
    await click('[data-forge-save]');
    expect(forgeCompileMock.mock.calls[0][1]).toEqual(updated);
    expect(host.querySelector('[data-forge-dependencies]')).not.toBeNull();
    expect(host.querySelector('[data-stage-dependencies]')).not.toBeNull();
  });

  it('requires a decision for each dependency and preserves multiple stage bindings on approval', async () => {
    const one = { id: 'd1', name: 'guide.md', kind: 'document', source: 'first', via: ['plugin'], status: 'available', digest: '1'.repeat(64) };
    const two = { ...one, id: 'd2', source: 'second', status: 'excluded', digest: null };
    const item = { candidateId: one.id, action: 'retain', purpose: 'reference', usage: 'optional', stageId: 's1' };
    const decisions = [item, { ...item, stageId: 's2', usage: 'required' },
      { candidateId: two.id, action: 'omit', purpose: 'not needed', usage: 'optional' }];
    const interview = { ...converged, workflows: [], revision: 12, consensus: 'Use shared notes', dependencyCandidates: [one, two], dependencyPlan: decisions };
    const send = vi.fn().mockResolvedValue('accepted');
    forgeGetSpecMock.mockResolvedValue(interview);
    confirmGeneration.mockResolvedValue({ ...interview, revision: 13 });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
    const approve = (id: string) => act(async () => host.querySelector<HTMLButtonElement>(`[data-dependency-candidate="${id}"] [data-dependency-approve]`)!.click());
    const confirm = host.querySelector<HTMLButtonElement>('[data-forge-confirm]')!;
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-review-materials]')!.click());
    await approve(two.id);
    expect(confirm.disabled).toBe(true);
    await approve(one.id);
    expect(confirm.disabled).toBe(false);
    await act(async () => confirm.click());
    expect(confirmGeneration.mock.calls[0][5]).toEqual(decisions);
  });

  describe('turn settlement subscription', () => {
    const plan = { ...converged, workflows: [], consensus: 'Initial plan', revision: 3 };
    const confirm = () => host.querySelector<HTMLButtonElement>('[data-forge-confirm]')!;

    function delayedRegistration() {
      let connect!: () => void;
      subscribeSettled.mockImplementationOnce(listener => new Promise(resolve => {
        connect = () => { settledListener = listener; resolve(() => { if (settledListener === listener) settledListener = null; }); };
      }));
      return () => connect();
    }

    it('catches the commit missed before registration when the initial snapshot arrives late', async () => {
      const connect = delayedRegistration();
      const latest = { ...plan, revision: 4, consensus: 'Newly committed plan' };
      let oldRead!: (value: typeof plan) => void, catchUp!: (value: typeof plan) => void;
      forgeGetSpecMock.mockImplementationOnce(() => new Promise(resolve => { oldRead = resolve; }))
        .mockImplementationOnce(() => new Promise(resolve => { catchUp = resolve; }));
      const send = vi.fn();
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
      // The first read captured revision 3. Revision 4 was committed (and notified) before connect.
      await act(async () => connect());
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(1);
      await act(async () => oldRead(plan));
      expect(host.textContent).toContain(plan.consensus);
      expect(confirm().disabled).toBe(true);
      await act(async () => confirm().click());
      expect(confirmGeneration).not.toHaveBeenCalled();
      await act(async () => catchUp(latest));
      expect(host.textContent).toContain(latest.consensus);
      expect(host.textContent).not.toContain(plan.consensus);
      expect(confirm().disabled).toBe(false);
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(2);
      expect(send).not.toHaveBeenCalled();
    });

    it('coalesces settlements during catch-up and waits for the last archive read', async () => {
      const connect = delayedRegistration();
      let finish!: (value: typeof plan) => void, finishLatest!: (value: typeof plan) => void;
      forgeGetSpecMock.mockResolvedValueOnce(plan).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
        .mockImplementationOnce(() => new Promise(resolve => { finishLatest = resolve; }));
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={vi.fn()} />));
      await act(async () => connect());
      await act(async () => { settledListener!(settled('completed', true)); settledListener!(settled('completed', true)); });
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(2);
      await act(async () => finish({ ...plan, revision: 4 }));
      expect(confirm().disabled).toBe(true);
      await act(async () => finishLatest({ ...plan, revision: 5, consensus: 'Latest plan' }));
      expect(host.textContent).toContain('Latest plan');
      expect(confirm().disabled).toBe(false);
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(3);
    });

    it('does not read again for an abandoned task when its invalidated first snapshot finally settles', async () => {
      const connect = delayedRegistration();
      let oldRead!: (value: typeof plan) => void;
      forgeGetSpecMock.mockImplementationOnce(() => new Promise(resolve => { oldRead = resolve; }))
        .mockResolvedValue({ ...plan, revision: 1, consensus: 'Replacement task' });
      await act(async () => root.render(<ForgePreviewPanel key={resource.key} resource={resource} />));
      await act(async () => connect());
      const next = { ...resource, taskUuid: 'another-task', key: 'replacement' };
      await act(async () => root.render(<ForgePreviewPanel key={next.key} resource={next} onSubmitPrompt={vi.fn()} />));
      await act(async () => oldRead(plan));
      expect(host.textContent).toContain('Replacement task');
      expect(host.textContent).not.toContain(plan.consensus);
      expect(confirm().disabled).toBe(false);
      expect(forgeGetSpecMock.mock.calls).toEqual([resource, next].map(r => [r.projectId, r.taskId, r.taskUuid]));
    });

    it.each(['read error', 'regressed revision'])('preserves the visible plan and blocks confirmation on %s until retry succeeds', async fault => {
      const connect = delayedRegistration();
      forgeGetSpecMock.mockResolvedValueOnce(plan);
      if (fault === 'read error') forgeGetSpecMock.mockRejectedValueOnce(new Error('archive unavailable'));
      else forgeGetSpecMock.mockResolvedValueOnce({ ...plan, revision: 2, consensus: 'Obsolete plan' });
      forgeGetSpecMock.mockResolvedValueOnce({ ...plan, revision: 4, consensus: 'Recovered plan' });
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={vi.fn()} />));
      await act(async () => connect());
      expect(host.textContent).toContain(plan.consensus);
      expect(confirm().disabled).toBe(true);
      await act(async () => button(host, '重试')!.click());
      expect(host.textContent).toContain('Recovered plan');
      expect(confirm().disabled).toBe(false);
      expect(subscribeSettled).toHaveBeenCalledTimes(1);
      expect(confirmGeneration).not.toHaveBeenCalled();
    });

    it('never sends a recommendation from a cached plan after the registered read fails', async () => {
      const connect = delayedRegistration();
      const pending = { ...plan, openQuestions: [{ question: 'Where?', recommendation: 'Here' }] };
      forgeGetSpecMock.mockResolvedValueOnce(pending).mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce(pending);
      const send = vi.fn().mockResolvedValue('accepted');
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
      await act(async () => connect());
      const adopt = () => button(host, '采用推荐')!;
      expect(adopt().disabled).toBe(true);
      await act(async () => adopt().click());
      expect(send).not.toHaveBeenCalled();
      await act(async () => button(host, '重试')!.click());
      expect(adopt().disabled).toBe(false);
      expect(subscribeSettled).toHaveBeenCalledTimes(1);
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(3);
    });

    it('never confirms without a listener and retries only the subscription and archive read', async () => {
      subscribeSettled.mockRejectedValueOnce(new Error('listen failed'));
      const revised = { ...plan, consensus: 'Revised plan', revision: 4 };
      const send = vi.fn().mockResolvedValue('accepted');
      forgeGetSpecMock.mockResolvedValueOnce(plan);
      confirmGeneration.mockResolvedValue({ ...plan, revision: 5 });
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
      expect(host.textContent).toContain(plan.consensus);
      await act(async () => confirm().click());
      expect(send).not.toHaveBeenCalled();
      expect(confirmGeneration).not.toHaveBeenCalled();
      expect(confirm().disabled).toBe(true);
      const alert = host.querySelector<HTMLElement>('[role="alert"]')!;
      expect(alert.textContent).toContain('草稿同步暂不可用');
      const retry = button(alert, '重试')!;
      let finish!: (value: typeof revised) => void;
      forgeGetSpecMock.mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
      await act(async () => { retry.click(); retry.click(); });
      expect(subscribeSettled).toHaveBeenCalledTimes(2);
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(2);
      expect(host.textContent).toContain(plan.consensus);
      expect(confirm().disabled).toBe(true);
      await act(async () => finish(revised));
      expect(host.textContent).toContain(revised.consensus);
      expect(host.querySelector('[role="alert"]')).toBeNull();
      expect(confirmGeneration).not.toHaveBeenCalled();
      expect(send).not.toHaveBeenCalled();
      await act(async () => { confirm().click(); confirm().click(); });
      expect(send).toHaveBeenCalledTimes(1);
      const id = send.mock.calls[0][1];
      expect(confirmGeneration).toHaveBeenCalledExactlyOnceWith(resource.projectId, resource.taskId, resource.taskUuid, 4, id);
      expect(confirm().disabled).toBe(true);
      forgeGetSpecMock.mockResolvedValue({ ...converged, revision: 6 });
      await act(async () => settledListener!(settled('completed', true, id)));
      expect(host.querySelector('[data-forge-save]:not(:disabled)')).not.toBeNull();
      expect(send).toHaveBeenCalledTimes(1);
    });

    it('keeps the plan visible but cannot send while registration is pending', async () => {
      let connect!: () => void;
      subscribeSettled.mockImplementationOnce(listener => new Promise(resolve => {
        connect = () => { settledListener = listener; resolve(() => { settledListener = null; }); };
      }));
      forgeGetSpecMock.mockResolvedValue(plan);
      confirmGeneration.mockResolvedValue({ ...plan, revision: 4 });
      const send = vi.fn().mockResolvedValue('accepted');
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
      expect(host.textContent).toContain(plan.consensus);
      await act(async () => confirm().click());
      expect(confirmGeneration).not.toHaveBeenCalled();
      expect(confirm().disabled).toBe(true);
      expect(host.querySelector('[role="status"]')).not.toBeNull();
      forgeGetSpecMock.mockResolvedValue({ ...plan, revision: 4, consensus: 'Updated while disconnected' });
      await act(async () => connect());
      expect(host.textContent).toContain('Updated while disconnected');
      expect(confirm().disabled).toBe(false);
      expect(send).not.toHaveBeenCalled();
      expect(subscribeSettled).toHaveBeenCalledTimes(1);
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(2);
    });

    it('disposes a late registration without refreshing the replacement preview', async () => {
      const unlisten = vi.fn();
      let connect!: () => void;
      subscribeSettled.mockImplementationOnce(() => new Promise(resolve => { connect = () => resolve(unlisten); }));
      forgeGetSpecMock.mockResolvedValue(plan);
      await act(async () => root.render(<ForgePreviewPanel key={resource.key} resource={resource} />));
      const next = { ...resource, taskUuid: 'replacement', key: 'replacement' };
      await act(async () => root.render(<ForgePreviewPanel key={next.key} resource={next} onSubmitPrompt={vi.fn()} />));
      await act(async () => connect());
      expect(unlisten).toHaveBeenCalledTimes(1);
      expect(confirm().disabled).toBe(false);
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(2);
    });

    it('blocks recommendation prompts when subscription fails', async () => {
      subscribeSettled.mockRejectedValueOnce(new Error('listen failed'));
      const send = vi.fn().mockResolvedValue('accepted');
      const question = { question: 'Where?', recommendation: 'Here' };
      forgeGetSpecMock.mockResolvedValue({ ...sampleSpec, openQuestions: [question] });
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
      const adopt = button(host, '采用推荐')!;
      await act(async () => adopt.click());
      expect(send).not.toHaveBeenCalled();
      expect(adopt.disabled).toBe(true);
      expect(host.querySelector('[data-forge-adopt-pending]')).toBeNull();
    });

    it('still saves locally but never starts an unobservable repair', async () => {
      subscribeSettled.mockRejectedValueOnce(new Error('listen failed'));
      const send = vi.fn().mockResolvedValue('accepted');
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValueOnce(repairable(1)).mockResolvedValueOnce(savedCreated);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
      await act(async () => button(host, '保存为工作流')!.click());
      expect(forgeCompileMock).toHaveBeenCalledTimes(1);
      expect(send).not.toHaveBeenCalled();
      expect(host.querySelector('[data-forge-repair-status]')?.textContent).toContain('修正请求没有发出去');
      await act(async () => button(host, '保存为工作流')!.click());
      expect(host.querySelector('[data-forge-saved]')).not.toBeNull();
      expect(subscribeSettled).toHaveBeenCalledTimes(1);
    });
  });

  it('only submits the reviewed consensus once, never treating it as a savable workflow', async () => {
    const plan = { ...converged, revision: 4, workflows: [], consensus: 'Test in parallel, stop on failure.' };
    const send = vi.fn().mockResolvedValue('accepted');
    forgeGetSpecMock.mockResolvedValue({ ...plan, openQuestions: sampleSpec.openQuestions });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
    expect(host.querySelector('[data-forge-save]')).toBeNull();
    expect(host.querySelector('[data-forge-confirm]:not(:disabled)')).toBeNull();
    forgeGetSpecMock.mockResolvedValue(plan);
    await act(async () => settledListener!(settled('completed', true)));
    expect(host.querySelector('[data-forge-save]')).toBeNull();
    expect(host.textContent).toContain(plan.consensus);
    expect(host.querySelector('[data-right-workspace-resource]')?.classList.contains('min-w-0')).toBe(true);
    expect(send).not.toHaveBeenCalled();
    const button = host.querySelector<HTMLButtonElement>('[data-forge-confirm]')!;
    confirmGeneration.mockResolvedValue({ ...plan, revision: 5 });
    await act(async () => { button.click(); button.click(); });
    expect(send).toHaveBeenCalledTimes(1);
    const id = send.mock.calls[0][1];
    expect(id).toBeTruthy();
    expect(confirmGeneration).toHaveBeenCalledExactlyOnceWith(resource.projectId, resource.taskId, resource.taskUuid, 4, id);
    expect(button.disabled).toBe(true);
    forgeGetSpecMock.mockResolvedValue({ ...converged, revision: 6 });
    await act(async () => settledListener!(settled('completed', true, id)));
    expect(host.querySelector('[data-forge-confirm]')).toBeNull();
    expect(host.querySelector('[data-forge-save]')).not.toBeNull();
    expect(forgeCompileMock).not.toHaveBeenCalled();
  });

  it('requires review after a conflict and lets the user retry an unaccepted confirmation', async () => {
    const plan = { ...converged, workflows: [], consensus: 'Initial plan', revision: 3 };
    const revised = { ...plan, consensus: 'Revised plan', revision: 4 };
    forgeGetSpecMock.mockResolvedValueOnce(plan).mockResolvedValue(revised);
    confirmGeneration.mockRejectedValueOnce({ code: 'forge/revision-conflict' })
      .mockResolvedValueOnce({ ...revised, revision: 5 });
    const send = vi.fn().mockResolvedValue('busy');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send} />));
    const confirm = () => host.querySelector<HTMLButtonElement>('[data-forge-confirm]')!;
    await act(async () => confirm().click());
    expect(send).not.toHaveBeenCalled();
    expect(host.textContent).toContain(revised.consensus);
    await act(async () => confirm().click());
    expect(send).toHaveBeenCalledTimes(1);
    expect(confirmGeneration.mock.calls[1][3]).toBe(4);
    expect(confirm().disabled).toBe(false);
    expect(host.querySelector('[role="alert"]')).not.toBeNull();
  });

  it('ignores a settled turn from a recycled task number before reading or displaying it', async () => {
    const original = { ...resource, taskUuid: 'original' };
    forgeGetSpecMock.mockResolvedValue(converged);
    await act(async () => root.render(<ForgePreviewPanel resource={original} />));
    await act(async () => settledListener!({ ...settled('failed', false), taskUuid: 'replacement' }));
    expect(host.querySelector('[data-forge-delta-notice]')).toBeNull();
    expect(forgeGetSpecMock.mock.calls).toEqual([[original.projectId, original.taskId, original.taskUuid]]);
  });

  it('does not publish a late compiler result into a replacement preview owner', async () => {
    let finish!: (outcome: ForgeCompileOutcomeVm) => void;
    const published = vi.fn();
    forgeGetSpecMock.mockResolvedValue(converged);
    forgeCompileMock.mockImplementation(() => new Promise(resolve => { finish = resolve; }));
    await act(async () => root.render(<ForgePreviewPanel key="original" resource={resource} onWorkflowTemplatesChange={published} />));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-save]')!.click());
    const replacement = { ...resource, taskUuid: 'replacement', key: 'replacement' };
    await act(async () => root.render(<ForgePreviewPanel key={replacement.key} resource={replacement} onWorkflowTemplatesChange={published} />));
    await act(async () => finish(savedCreated));
    expect(published).not.toHaveBeenCalled();
    expect(host.querySelector('[data-forge-saved]')).toBeNull();
  });

  it('keeps the newer archived draft when an older compile response arrives later', async () => {
    const old = { ...converged, revision: 4, name: 'Earlier' };
    const current = { ...converged, revision: 6, name: 'Latest' };
    forgeGetSpecMock.mockResolvedValueOnce(old).mockResolvedValueOnce(current);
    let finish: (value: ForgeCompileOutcomeVm) => void = () => {};
    forgeCompileMock.mockReturnValue(new Promise(resolve => { finish = resolve; }));
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => !!host.querySelector('[data-forge-save]'));
    await act(async () => (host.querySelector('[data-forge-save]') as HTMLElement).click());
    await act(async () => settledListener?.(settled('completed', true)));
    await until(() => host.querySelector('[data-forge-workflow-name]')?.textContent === 'Latest');
    await act(async () => finish({ ...savedCreated, spec: { ...old, revision: 5 } }));
    expect(host.querySelector('[data-forge-workflow-name]')?.textContent).toBe('Latest');
    expect(host.querySelector('[data-forge-saved]')).toBeNull();
  });

  it('can save a healthy workflow as a named copy without first failing an update', async () => {
    const workflow = { ...converged.workflows![0], id: 'delivery-draft', name: '交付前并行检查' };
    const draft = { ...converged, revision: 2, name: workflow.name, workflows: [workflow] };
    const saved = { ...draft, revision: 3 };
    const name = '交付前并行检查（无障碍版）';
    const copied = { ...saved, name, revision: 4, workflows: [{ ...workflow, name }] };
    forgeGetSpecMock.mockResolvedValue(draft);
    forgeCompileMock.mockResolvedValueOnce({ ...savedCreated, spec: saved })
      .mockResolvedValueOnce({ ...savedCreated, templateIds: ['copy-id'], spec: copied });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => !!host.querySelector('[data-forge-save]'));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-save]')!.click());
    const openCopy = button(host, '另存为新工作流');
    expect(openCopy).toBeDefined();
    await act(async () => openCopy!.click());
    expect(forgeCompileMock).toHaveBeenCalledTimes(1);
    const form = host.querySelector<HTMLFormElement>('[data-forge-copy]')!;
    const input = form.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, name);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => form.querySelector<HTMLButtonElement>('button[type="submit"]')!.click());
    expect(forgeCompileMock).toHaveBeenLastCalledWith(resource.projectId, saved, { taskId: resource.taskId, taskUuid: resource.taskUuid }, 1, { workflowId: workflow.id, name });
    expect(host.querySelector('[data-forge-copy]')).toBeNull();
  });

  it('offers an explicit copy only for the unavailable bound workflow', async () => {
    const workflow = { ...converged.workflows![0], id: 'draft-workflow' };
    const spec = { ...converged, revision: 7, workflows: [workflow] };
    forgeGetSpecMock.mockResolvedValue(spec);
    forgeCompileMock.mockRejectedValueOnce({ code: 'forge/target-unavailable', params: { workflow: workflow.id } })
      .mockResolvedValueOnce({ ...savedCreated, spec: { ...spec, revision: 8 } });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => !!host.querySelector('[data-forge-save]'));
    await act(async () => (host.querySelector('[data-forge-save]') as HTMLElement).click());
    expect(forgeCompileMock).toHaveBeenCalledTimes(1);
    const input = host.querySelector('[data-forge-copy] input') as HTMLInputElement;
    expect(input).not.toBeNull();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Recovered');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => (host.querySelector('[data-forge-copy] button') as HTMLElement).click());
    expect(forgeCompileMock).toHaveBeenLastCalledWith(resource.projectId, spec, { taskId: resource.taskId, taskUuid: resource.taskUuid }, 1, { workflowId: workflow.id, name: 'Recovered' });
    expect(host.querySelector('[data-forge-copy]')).toBeNull();
  });

  it('offers role-conflict recovery only for the reported workflow and forgets a cancelled copy name', async () => {
    const workflows = ['first', 'second'].map(id => ({ id, name: `Review (${id})`, stages: [{
      ...stage, id: `stage-${id}`, role: { custom: { profileName: 'reviewer' } }, profileId: `reviewer-${id}`, roleDefinition: 'Review the output.',
    }] }));
    const spec = { ...converged, revision: 7, workflows };
    const conflict = (workflow: string) => ({ code: 'forge/role-revision-conflict', params: { workflow, role: 'reviewer' } });
    forgeGetSpecMock.mockResolvedValue(spec);
    forgeCompileMock.mockRejectedValueOnce(conflict('second')).mockRejectedValueOnce(conflict('first'))
      .mockResolvedValueOnce({ ...savedCreated, spec: { ...spec, revision: 8 } });
    const save = () => act(async () => host.querySelector<HTMLButtonElement>('[data-forge-save]')!.click());
    const formFor = (id: string) => host.querySelector(`[data-forge-stage-card="stage-${id}"]`)!.closest('section')!.querySelector<HTMLFormElement>('[data-forge-copy]');
    const typeName = (form: HTMLFormElement, name: string) => act(async () => {
      const input = form.querySelector('input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, name);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await save();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain('reviewer');
    expect(formFor('first')).toBeNull();
    expect(formFor('second')).not.toBeNull();
    await typeName(formFor('second')!, 'discard this name');
    await act(async () => button(formFor('second')!, '取消')!.click());
    expect(host.querySelector('[data-forge-copy]')).toBeNull();
    expect(forgeCompileMock).toHaveBeenCalledTimes(1);
    await save();
    expect(formFor('second')).toBeNull();
    expect(formFor('first')?.querySelector('input')?.value).toBe('');
    await typeName(formFor('first')!, 'Recovered');
    await act(async () => formFor('first')!.requestSubmit());
    expect(forgeCompileMock).toHaveBeenCalledTimes(3);
    expect(forgeCompileMock).toHaveBeenLastCalledWith(resource.projectId, spec, { taskId: resource.taskId, taskUuid: resource.taskUuid }, 1, { workflowId: 'first', name: 'Recovered' });
    expect(host.querySelector('[data-forge-copy]')).toBeNull();
  });

  it('shows the empty guidance while the session has produced no spec archive', async () => {
    forgeGetSpecMock.mockResolvedValue(null);
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => host.textContent?.includes('对话开始梳理流程') ?? false);
  });

  it('renders stage contracts and open questions from the archived spec', async () => {
    forgeGetSpecMock.mockResolvedValue(sampleSpec);
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => host.textContent?.includes('实现登录并验证') ?? false);

    // goal 四要素解析为结构化行:要素标签与内容分行呈现(角标形式样例)。
    const rows = [...host.querySelectorAll('dl div')];
    expect(rows.length).toBeGreaterThanOrEqual(4);
    expect(rows[0].textContent).toContain('输入');
    expect(rows[0].textContent).toContain('需求');
    expect(rows[3].textContent).toContain('验收');
    expect(rows[3].textContent).toContain('测试通过');
    // 产物契约与失败策略投影。
    expect(host.textContent).not.toContain('JSON 产物');
    await act(async () => button(host, '技术细节')?.click());
    expect(host.textContent).toContain('JSON 产物');
    expect(host.textContent!.replace(/\s/g, '')).toContain('$.ok==true');
    expect(host.textContent).toContain('自动重试');
    expect(host.textContent).toContain('人工复核');
    // custom 角色显示 profile 名(后端线上的字段是 profileName)。
    expect(host.textContent).toContain('联调');
    expect(host.textContent).not.toContain('undefined');
    // 未收敛项可见。
    expect(host.textContent).toContain('失败后是否自动开新轮?');
    // 蓝图画布必须有确定高度：GraphView 跟随父容器高度，滚动区里的父容器若不给出
    // 高度，画布会塌缩成一条线（真机：蓝图看起来像一条分割线）。
    const graphFrame = host.querySelector('[data-forge-spec-graph]') as HTMLElement;
    // 两个阶段 + 起止端点按成功路径纵向堆叠（不计失败回路）。
    expect(parseFloat(graphFrame.style.height)).toBe(388);
  });

  it('labels structured goals without parsing the author’s language and preserves projected prose', async () => {
    const goal = { input: 'Requisitos', output: 'Relatório', boundary: 'Não implantar', acceptance: 'Verificações aprovadas' };
    const original = 'Input: an editor note, not a generated goal.';
    forgeGetSpecMock.mockResolvedValue({ ...sampleSpec, workflows: [{ ...sampleSpec.workflows![0], stages: [
      { ...stage, id: 'typed', goal }, { ...stage, id: 'projected', role: 'unassigned', goal: { original } },
    ] }] });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => host.textContent?.includes('Verificações aprovadas') ?? false);
    const rows = [...host.querySelectorAll('[data-forge-stage-card="typed"] dd')];
    expect(rows.map(row => row.textContent)).toEqual(Object.values(goal));
    expect(host.querySelector('[data-forge-stage-card="projected"] p')?.textContent).toBe(original);
    expect(host.querySelector('[data-forge-stage-card="projected"]')?.textContent).toContain('无角色');
  });

  it('shows distinct step names on the blueprint and cards when workers share an artifact key', async () => {
    const ids = ['api-check', 'ui-check', 'report'];
    forgeGetSpecMock.mockResolvedValue({ ...converged, workflows: [{ name: '交付前并行检查',
      stages: ids.map(id => ({ ...stage, id, artifact: 'implementation-result' })),
      parallelGroups: [{ id: 'checks', branches: [{ id: 'api', stages: [ids[0]] }, { id: 'ui', stages: [ids[1]] }], maxParallel: 2, onFailure: 'end' }],
    }] });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => !!host.querySelector('[data-blueprint-node="report"]'));
    for (const id of ids) {
      expect(host.querySelector(`[data-blueprint-node="${id}"]`)?.textContent).toBe(id);
      expect(host.querySelector(`[data-forge-stage-card="${id}"] button`)?.textContent).toContain(id);
    }
    expect(host.textContent).not.toContain('implementation-result');
    await act(async () => button(host, '技术细节')?.click());
    expect(host.textContent).toContain('implementation-result');
  });

  it('previews a fork, ordered branch and shared join without connecting siblings', async () => {
    forgeGetSpecMock.mockResolvedValue({...converged, workflows: [{name: 'fixture',
      stages: ['api', 'tests', 'ui', 'report'].map(id => ({...stage, id})),
      parallelGroups: [{id: 'fork', branches: [{id: 'backend', stages: ['api', 'tests']}, {id: 'interface', stages: ['ui']}], maxParallel: 1, onFailure: 'end'}],
    }]});
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => !!host.querySelector('[data-route]'));
    const routes = [...host.querySelectorAll('[data-route]')].map(e => e.getAttribute('data-route')!);
    const destination = (id: string) => routes.filter(r => r.startsWith(`${id}/success/`)).map(r => r.split('/')[2]);
    expect(destination('tests')).not.toContain('ui');
    expect(destination('api')).toEqual(['tests']);
    expect(destination('tests')).toEqual(destination('ui'));
    expect(destination(destination('tests')[0])).toEqual(['report']);
    expect(routes.some(r => r.endsWith('/success/api') && routes.includes(r.replace('/success/api', '/success/ui')))).toBe(true);
  });

  it('writes the group card CAS, projects the receipt and reloads its archived outer route', async () => {
    const group = { id: 'checks', maxParallel: 2, branches: [{ id: 'q', stages: ['quantity'] }, { id: 'd', stages: ['date'] }] };
    const specWith = (onFailure: ForgeStageVm['onFailure'], revision: number): ForgeSpecVm => ({ ...converged, revision,
      workflows: [{ id: 'wf-check', name: 'Review', stages: ['quantity','date','report'].map(id => ({...stage, id})), parallelGroups: [{ ...group, onFailure }] }] });
    let archive = specWith('end', 7);
    forgeGetSpecMock.mockImplementation(async () => archive);
    setGroupFailure.mockImplementation(async (_p, _t, _u, _g, policy) => (archive = specWith(policy, 8)));
    const render = () => act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await render();
    const card = () => host.querySelector<HTMLElement>('[data-forge-group-card="checks"]');
    expect(card()).not.toBeNull();
    const combo = () => card()!.querySelector<HTMLButtonElement>('[role="combobox"]')!;
    HTMLElement.prototype.scrollIntoView ??= () => {};
    await act(async () => combo().dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })));
    const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(el => el.textContent === '跳回指定阶段')
      ?? [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(el => el.textContent?.includes('跳'));
    expect(option).toBeTruthy();
    await act(async () => option!.click());
    expect(setGroupFailure).toHaveBeenCalledExactlyOnceWith(resource.projectId, resource.taskId, resource.taskUuid, 'checks', {goto: 'report'},
      {workflowId:'wf-check', revision:7, onFailure:'end'});
    expect(card()!.textContent).toContain('report');
    expect(card()!.querySelector('[role="checkbox"]')).toBeNull();
    await act(async () => root.render(null));
    await render();
    expect(card()!.textContent).toContain('report');
    expect(host.querySelector('[data-route="$forge:wf-check:join:checks/failure/report"]')).not.toBeNull();
  });

  it('shows the actual retry scope for a branch worker and a report routed back to its group', async () => {
    forgeGetSpecMock.mockResolvedValue({ ...converged, workflows: [{ id: 'order', name: 'fixture',
      stages: [{ ...stage, id: 'quantity', onFailure: 'retry' }, { ...stage, id: 'date', onFailure: 'end' },
        { ...stage, id: 'report', onFailure: { goto: 'checks', continueSession: false } }],
      parallelGroups: [{ id: 'checks', branches: [{ id: 'q', stages: ['quantity'] }, { id: 'd', stages: ['date'] }], maxParallel: 2, onFailure: 'end' }],
    }] });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => !!host.querySelector('[data-forge-stage-failure="report"]'));
    const routes = [...host.querySelectorAll('[data-route]')].map(e => e.getAttribute('data-route'));
    expect(routes).toContain('quantity/failure/quantity');
    expect(routes).toContain('report/failure/$forge:order:fork:checks');
    expect(host.querySelector('[data-forge-stage-failure="report"]')?.textContent).toMatch(/重新执行整组.*quantity.*date/);
    expect(host.querySelector('[data-forge-stage-failure="quantity"]')?.textContent).toContain('仅重试：quantity');
  });

  it('structures the natural colon form of goal elements into labeled rows', async () => {
    // 真机验收回归:模型常以「输入：…；产出：…」段落表达,同样结构化展示。
    const spec: ForgeSpecVm = {
      ...sampleSpec,
      workflows: [{
        name: '文章摘要事实核查',
        stages: [{
          ...stage,
          goal: '输入：用户提供的文章原文；产出：中文 markdown 要点总结；边界：只提炼要点，不做事实真伪判断，不改写原文观点；验收：要点覆盖文章全部核心信息，无遗漏。',
          artifact: '要点总结',
          outputKind: 'markdown',
          schemaHint: null,
          successCondition: null,
        }],
      }],
      openQuestions: [],
    };
    forgeGetSpecMock.mockResolvedValue(spec);
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => host.textContent?.includes('文章摘要事实核查') ?? false);

    const rows = [...host.querySelectorAll('dl div')];
    expect(rows).toHaveLength(4);
    expect(rows[0].textContent).toContain('用户提供的文章原文');
    expect(rows[1].textContent).toContain('中文 markdown 要点总结');
    expect(rows[2].textContent).toContain('不做事实真伪判断');
    expect(rows[3].textContent).toContain('无遗漏');
    // markdown 产物行可见,无成功条件时不渲染该码片段。
    await act(async () => button(host, '技术细节')?.click());
    expect(host.textContent).toContain('Markdown 产物');
  });

  it('shows recovery guidance instead of initial generation when a seeded draft is missing', async () => {
    forgeGetSpecMock.mockRejectedValue({ code: 'forge/draft-missing', params: {} });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => host.textContent?.includes('此会话的生成草稿已丢失') ?? false);
    expect(host.querySelector('[data-forge-confirm]')).toBeNull();
    expect(host.textContent).not.toContain('对话开始梳理流程');
  });

  it('distinguishes a failed archive read from an empty archive, and retries in place', async () => {
    forgeGetSpecMock.mockRejectedValueOnce(new Error('io'));
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => host.textContent?.includes('生成草稿读取失败') ?? false);
    // 读取失败不能伪装成“会话还没有草稿”。
    expect(host.textContent).toContain('生成草稿读取失败');
    expect(host.textContent).not.toContain('对话开始梳理流程');

    forgeGetSpecMock.mockResolvedValue(converged);
    await act(async () => button(host, '重试')?.click());
    await until(() => host.textContent?.includes('实现登录并验证') ?? false);
    expect(host.textContent).not.toContain('生成草稿读取失败');
  });

  it('blocks compile while open questions remain, then compiles and offers the trial entry', async () => {
    forgeGetSpecMock.mockResolvedValue(sampleSpec);
    forgeCompileMock.mockResolvedValue(savedCreated);
    forgeStartTrialMock.mockResolvedValue({ projectId: 'project-a', taskId: 'task-trial', taskUuid: 'task-trial-uuid', title: '试运行' });
    const onTemplatesChange = vi.fn();
    const onTrialStarted = vi.fn();
    const props = { onWorkflowTemplatesChange: onTemplatesChange, onTrialSessionStarted: onTrialStarted };
    await act(async () => root.render(<ForgePreviewPanel resource={resource} {...props} />));
    await until(() => host.querySelector('[data-forge-open-questions]') !== null);

    // 未收敛(openQuestions 非空):编译禁用,试运行不出现。
    expect(button(host, '保存为工作流')).toBeUndefined();
    expect(button(host, '试运行第一步')).toBeUndefined();

    // 收敛后:卸载重挂载(新会话轮/重开 Tab 的等价形态),编译可用,调用
    // forgeCompile 并刷新模板库;试运行入口出现。
    forgeGetSpecMock.mockResolvedValue(converged);
    await act(async () => root.render(null));
    await act(async () => root.render(<ForgePreviewPanel resource={resource} {...props} />));
    await until(() => button(host, '保存为工作流')?.disabled === false);
    await act(async () => button(host, '保存为工作流')?.click());
    await until(() => host.textContent?.includes('已创建 1 个工作流模板') ?? false);
    expect(forgeCompileMock).toHaveBeenCalledWith('project-a', converged, { taskId: resource.taskId, taskUuid: resource.taskUuid }, 1);
    expect(onTemplatesChange).toHaveBeenCalledWith(templates);

    await act(async () => button(host, '试运行第一步')?.click());
    expect(forgeStartTrialMock).toHaveBeenCalledWith('project-a', 'wf-1', trial.revision, converged.intent, trialOwner);
    expect(onTrialStarted).toHaveBeenCalledWith({ projectId: 'project-a', taskId: 'task-trial', taskUuid: 'task-trial-uuid', runId: 'fixture-run' });

    expect(host.querySelector('[data-forge-saved]')).not.toBeNull();
    expect(host.textContent).not.toContain('升级对照');
  });

  it('discloses saved entry group trial scope before starting any branch', async () => {
    const workflow = {entry: 'gate', nodes: [{type: 'parallel-group', id: 'gate', maxParallel: 1,
      branches: [{id: 'api', stages: ['api']}, {id: 'ui', stages: ['ui']}]}]};
    forgeGetSpecMock.mockResolvedValue(converged);
    forgeCompileMock.mockResolvedValue({...savedCreated, trial: {...trial, group: {branches: 2, cap: 1}}, templates:{...templates, templates:[{id:'wf-1', name:'saved', workflow}]}});
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => !!button(host, '保存为工作流'));
    await act(async () => button(host, '保存为工作流')?.click());
    await until(() => !!host.querySelector('[data-forge-saved]'));
    expect(forgeStartTrialMock).not.toHaveBeenCalled();
    expect(host.querySelector('[data-forge-group-trial]')?.textContent).toContain('2 个分支');
    expect(host.querySelector('[data-forge-group-trial]')?.textContent).toContain('最多同时运行 1 个');
    await act(async () => button(host, '试运行首个并行组')?.click());
    expect(forgeStartTrialMock).toHaveBeenCalledWith('project-a', 'wf-1', trial.revision, converged.intent, trialOwner);
  });

  it('refreshes a changed trial disclosure without starting until a second click', async () => {
    const first = { templateId: 'wf-1', revision: 'review-A', group: { branches: 2, cap: 1 } };
    const latest = { ...first, revision: 'review-B', group: { branches: 3, cap: 2 } };
    const workflow = { entry: 'gate', nodes: [{ type: 'parallel-group', id: 'gate', maxParallel: 1, branches: [{}, {}] }] };
    forgeGetSpecMock.mockResolvedValue(converged);
    forgeCompileMock.mockResolvedValue({ ...savedCreated, trial: first, templates: { ...templates, templates: [{ id: first.templateId, name: 'saved', workflow }] } });
    forgeStartTrialMock.mockRejectedValueOnce({ code: 'forge/stale-trial', params: { current: latest } })
      .mockResolvedValueOnce({ projectId: resource.projectId, taskId: 'trial-b', taskUuid: 'trial-b-uuid' });
    const started = vi.fn();
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onTrialSessionStarted={started} />));
    await act(async () => button(host, '保存为工作流')!.click());
    expect(host.querySelector('[data-forge-group-trial]')?.textContent).toContain('2 个分支');
    await act(async () => button(host, '试运行首个并行组')!.click());
    expect(forgeStartTrialMock.mock.calls).toEqual([[resource.projectId, first.templateId, first.revision, converged.intent, trialOwner]]);
    expect(started).not.toHaveBeenCalled();
    expect(host.querySelector('[data-forge-group-trial]')?.textContent).toContain('3 个分支');
    expect(host.querySelector('[data-forge-group-trial]')?.textContent).toContain('最多同时运行 2 个');
    expect(host.querySelector('[role="alert"]')?.textContent).toContain('重新确认');
    await act(async () => button(host, '试运行首个并行组')!.click());
    expect(forgeStartTrialMock.mock.calls[1]).toEqual([resource.projectId, latest.templateId, latest.revision, converged.intent, trialOwner]);
    expect(started).toHaveBeenCalledExactlyOnceWith({ projectId: resource.projectId, taskId: 'trial-b', taskUuid: 'trial-b-uuid', runId: 'fixture-run' });
  });

  describe('manual trial review', () => {
    const sample = '  合成验收样例：保留原输入  ';
    const latest = { ...trial, revision: 'review-B', group: { branches: 3, cap: 2 } };
    const stale = { code: 'forge/stale-trial', params: { current: latest } };
    const input = () => host.querySelector<HTMLInputElement>('[data-forge-trial-sample] input');
    const form = () => host.querySelector<HTMLFormElement>('[data-forge-trial-sample]')!;
    const openSample = async () => {
      await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-saved] button')!.click());
    };
    const renderResource = async (target: ForgePreviewWorkspaceResource, started: () => void) => {
      // Match the public workspace host's keyed resource boundary.
      await act(async () => root.render(<ForgePreviewPanel key={target.key} resource={target} onTrialSessionStarted={started} />));
      await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-save]')!.click());
    };
    const setup = async () => {
      const started = vi.fn();
      forgeGetSpecMock.mockResolvedValue({ ...converged, intent: '' });
      forgeCompileMock.mockResolvedValue(savedCreated);
      await renderResource(resource, started);
      await openSample();
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input(), sample);
        input()!.dispatchEvent(new Event('input', { bubbles: true }));
      });
      return started;
    };
    const submit = async () => act(async () => form().requestSubmit());

    it('retains the exact typed sample across a stale disclosure and waits for reconfirmation', async () => {
      const started = await setup();
      forgeStartTrialMock.mockRejectedValueOnce(stale).mockResolvedValueOnce({ projectId: resource.projectId, taskId: 'trial-b', taskUuid: 'trial-b-uuid' });
      await submit();
      expect(host.querySelector('[data-forge-group-trial]')?.textContent).toContain('3 个分支');
      expect(host.querySelector('[role="alert"]')?.textContent).toContain('重新确认');
      expect(input()?.value).toBe(sample);
      expect(started).not.toHaveBeenCalled();
      expect(forgeStartTrialMock.mock.calls).toEqual([[resource.projectId, trial.templateId, trial.revision, sample.trim(), trialOwner]]);
      await submit();
      expect(forgeStartTrialMock.mock.calls[1]).toEqual([resource.projectId, trial.templateId, latest.revision, sample.trim(), trialOwner]);
      expect(started).toHaveBeenCalledExactlyOnceWith({ projectId: resource.projectId, taskId: 'trial-b', taskUuid: 'trial-b-uuid', runId: 'fixture-run' });
      expect(input()).toBeNull();
      await openSample();
      expect(input()?.value).toBe('');
    });

    it('clears the stale sample and notice on cancel without retrying', async () => {
      await setup();
      forgeStartTrialMock.mockRejectedValueOnce(stale);
      await submit();
      expect(button(host, '取消')).toBeDefined();
      await act(async () => button(host, '取消')!.click());
      expect(input()).toBeNull();
      expect(host.querySelector('[role="alert"]')).toBeNull();
      await openSample();
      expect(input()?.value).toBe('');
      expect(forgeStartTrialMock).toHaveBeenCalledTimes(1);
    });

    it('starts only one request for repeated submissions before React disables the form', async () => {
      await setup();
      forgeStartTrialMock.mockReturnValue(new Promise(() => {}));
      await act(async () => { form().requestSubmit(); form().requestSubmit(); });
      expect(input()?.disabled).toBe(true);
      expect(forgeStartTrialMock).toHaveBeenCalledTimes(1);
    });

    it('does not carry a sample, stale disclosure or request completion into a replacement template', async () => {
      const started = await setup();
      let abandon!: () => void;
      forgeStartTrialMock.mockReturnValueOnce(new Promise((_, reject) => { abandon = () => reject(stale); }));
      await submit();
      // A new draft arrives while the old template's command is in flight.
      forgeGetSpecMock.mockResolvedValueOnce({ ...converged, intent: '', revision: 2, name: 'Replacement' });
      await act(async () => settledListener?.(settled('completed', true)));
      const replacement = { ...trial, templateId: 'wf-2' };
      forgeCompileMock.mockResolvedValueOnce({ ...savedCreated, trial: replacement, templateIds: [replacement.templateId] });
      await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-save]')!.click());
      await openSample();
      expect(input()?.value).toBe('');
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input(), 'second sample');
        input()!.dispatchEvent(new Event('input', { bubbles: true }));
      });
      let finish!: () => void;
      forgeStartTrialMock.mockReturnValueOnce(new Promise(resolve => { finish = () => resolve({ projectId: resource.projectId, taskId: 'second-trial', taskUuid: 'second-trial-uuid' }); }));
      await submit();
      await act(async () => abandon());
      expect(input()?.disabled).toBe(true);
      expect(input()?.value).toBe('second sample');
      expect(host.querySelector('[role="alert"]')).toBeNull();
      expect(started).not.toHaveBeenCalled();
      await act(async () => finish());
      expect(forgeStartTrialMock.mock.calls).toEqual([
        [resource.projectId, trial.templateId, trial.revision, sample.trim(), trialOwner],
        [resource.projectId, replacement.templateId, replacement.revision, 'second sample', { ...trialOwner, draftRevision: 2 }],
      ]);
      expect(started).toHaveBeenCalledExactlyOnceWith({ projectId: resource.projectId, taskId: 'second-trial', taskUuid: 'second-trial-uuid', runId: 'fixture-run' });
    });

    it.each(['projectId', 'taskId', 'taskUuid'] as const)('ignores a late trial completion after changing %s', async field => {
      const started = await setup();
      let finish!: () => void;
      forgeStartTrialMock.mockReturnValueOnce(new Promise(resolve => { finish = () => resolve({ projectId: resource.projectId, taskId: 'abandoned', taskUuid: 'abandoned-uuid' }); }));
      await submit();
      const next = { ...resource, [field]: 'other', key: `preview-other-${field}` };
      await renderResource(next, started);
      await openSample();
      expect(input()?.value).toBe('');
      await act(async () => finish());
      expect(started).not.toHaveBeenCalled();
      expect(input()?.value).toBe('');
      expect(forgeStartTrialMock).toHaveBeenCalledTimes(1);
    });
  });

  it('collects a sample requirement when the archived intent is blank before starting a trial', async () => {
    // 真机评审回归：编辑既有模板进入生成会话后，反投影草稿的 intent 为空。试运行
    // 按钮必须先向用户收集样例需求，空样例不发起任何任务创建。
    const blankIntent = { ...converged, intent: '' };
    forgeGetSpecMock.mockResolvedValue(blankIntent);
    forgeCompileMock.mockResolvedValue(savedCreated);
    forgeStartTrialMock.mockResolvedValue({ projectId: 'project-a', taskId: 'task-trial', taskUuid: 'task-trial-uuid' });
    const onTrialStarted = vi.fn();
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onTrialSessionStarted={onTrialStarted} />));
    await until(() => button(host, '保存为工作流')?.disabled === false);
    await act(async () => button(host, '保存为工作流')?.click());
    await until(() => !!host.querySelector('[data-forge-saved]'));

    await act(async () => button(host, '试运行第一步')?.click());
    expect(forgeStartTrialMock).not.toHaveBeenCalled();
    expect(onTrialStarted).not.toHaveBeenCalled();

    const form = host.querySelector<HTMLFormElement>('[data-forge-trial-sample]');
    expect(form).not.toBeNull();
    expect([...host.querySelectorAll('button')].filter(b => b.textContent === '试运行第一步')).toHaveLength(1);
    const input = form!.querySelector('input')!;
    // 空白样例仍不发起：提交按钮禁用。
    const submit = form!.querySelector<HTMLButtonElement>('button[type="submit"]')!;
    expect(submit.disabled).toBe(true);
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, '   ');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(submit.disabled).toBe(true);

    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, '合成交付样例');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => submit.click());
    expect(forgeStartTrialMock).toHaveBeenCalledWith('project-a', 'wf-1', trial.revision, '合成交付样例', trialOwner);
    expect(onTrialStarted).toHaveBeenCalledWith({ projectId: 'project-a', taskId: 'task-trial', taskUuid: 'task-trial-uuid', runId: 'fixture-run' });
    // 成功启动后表单收起，不再重复收集。
    expect(host.querySelector('[data-forge-trial-sample]')).toBeNull();
  });

  it('keeps publication blocked after a failed decision send and lets the user check the actual policy', async () => {
    const question = { question: 's1 失败后怎么办？', recommendation: '人工检查' };
    forgeGetSpecMock.mockResolvedValue({ ...sampleSpec, openQuestions: [question] });
    const submit = vi.fn().mockResolvedValue('unavailable');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
    await act(async () => button(host, '采用推荐')!.click());
    expect(host.querySelector('[data-forge-answered-question]')?.textContent).toContain('人工检查');
    expect(host.querySelector<HTMLButtonElement>('[data-forge-save]')?.disabled).toBe(true);
    expect(host.querySelector('[data-forge-answer-review]')?.textContent).toContain('2');
    expect(forgeCompileMock).not.toHaveBeenCalled();
    await act(async () => button(host, '查看第 2 版定义')!.click());
    expect(host.querySelector('[data-forge-review-stage="s1"]')?.textContent).toContain('重试');
    const decisions = [{ question: question.question, answer: question.recommendation }];
    forgeGetSpecMock.mockResolvedValue({ ...converged, revision: 3, answeredQuestions: decisions, answerReviewRequired: true });
    submit.mockResolvedValue('accepted');
    await act(async () => { button(host, '重新发送已采纳答案')!.click(); button(host, '重新发送已采纳答案')!.click(); });
    expect(submit).toHaveBeenCalledTimes(2);
    expect(recordAnswers).toHaveBeenCalledTimes(1);
    const retryId = submit.mock.calls[1][1];
    expect(retryId).toBeTruthy();
    expect(retryId).not.toEqual(submit.mock.calls[0][1]);
    await act(async () => settledListener!(settled('completed', true, submit.mock.calls[0][1])));
    expect(button(host, '重新发送已采纳答案')?.disabled).toBe(true);
    expect(host.querySelector('[data-forge-review-stage="s1"]')).toBeNull();
    await act(async () => settledListener!(settled('completed', true, retryId)));
    expect(button(host, '重新发送已采纳答案')?.disabled).toBe(false);
    expect(host.querySelector<HTMLButtonElement>('[data-forge-save]')?.disabled).toBe(true);
    const updated = { ...converged, revision: 4, workflows: [{ ...sampleSpec.workflows![0], stages: [{ ...stage, manualCheck: true, onFailure: 'manual-check' }] }], answeredQuestions: decisions, answerReviewRequired: true };
    forgeGetSpecMock.mockResolvedValue(updated);
    await act(async () => settledListener!(settled('completed', true, 'corrected')));
    await act(async () => button(host, '查看第 4 版定义')!.click());
    expect(host.querySelector('[data-forge-review-stage="s1"]')?.textContent).toContain('人工');
    reviewAnswerDefinition.mockResolvedValue({ ...updated, revision: 5, answerReviewRequired: false });
    await act(async () => button(host, '我已核对，第 4 版')!.click());
    expect(reviewAnswerDefinition).toHaveBeenCalledExactlyOnceWith(resource.projectId, resource.taskId, resource.taskUuid, 4);
    expect(forgeCompileMock).not.toHaveBeenCalled();
    expect(host.querySelector<HTMLButtonElement>('[data-forge-save]')?.disabled).toBe(false);
  });

  it('sends only the chosen recommendation once and clears the sent marker when the turn settles', async () => {
    const question = { question: '测试失败后去哪里？', recommendation: '回到开发' };
    forgeGetSpecMock.mockResolvedValue({ ...sampleSpec, openQuestions: [question] });
    const submit = vi.fn().mockResolvedValue('accepted');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
    await until(() => !!button(host, '采用推荐'));
    const adopt = button(host, '采用推荐')!;
    await act(async () => { adopt.click(); adopt.click(); });
    // Re-entry is blocked by the pending adoption: one decision, one message.
    expect(submit).toHaveBeenCalledTimes(1);
    expect(submit.mock.calls[0][0]).toContain(question.recommendation);
    expect(recordAnswers).toHaveBeenCalledTimes(1);
    expect(host.querySelector('[data-forge-adopt-pending]')).not.toBeNull();
    expect(button(host, '保存为工作流')?.disabled).toBe(true);
    // The archived answer arrives as a newer revision than the recorded decision.
    forgeGetSpecMock.mockResolvedValue({ ...converged, revision: 2 });
    await act(async () => settledListener?.(settled('completed', true, submit.mock.calls[0][1])));
    await until(() => host.querySelector('[data-forge-open-questions]') === null);
    expect(host.querySelector('[data-forge-adopt-pending]')).toBeNull();
  });

  it('records the decision in the archive before the message goes out and shows it decided at once', async () => {
    const question = { question: '测试失败后去哪里？', recommendation: '回到开发' };
    forgeGetSpecMock.mockResolvedValue({ ...sampleSpec, revision: 5, openQuestions: [question] });
    const submit = vi.fn().mockResolvedValue('accepted');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
    await until(() => !!button(host, '采用推荐'));
    await act(async () => button(host, '采用推荐')!.click());
    await until(() => submit.mock.calls.length === 1);
    // The archive accepted the decision for the exact revision on screen, before the prompt.
    expect(recordAnswers).toHaveBeenCalledTimes(1);
    expect(recordAnswers.mock.calls[0]!.slice(3)).toEqual([5, [{ question: question.question, answer: question.recommendation }]]);
    expect(recordAnswers.mock.invocationCallOrder[0]!).toBeLessThan(submit.mock.invocationCallOrder[0]!);
    // Status changes immediately: no open card, one decision, the message still marked as sent.
    expect(host.querySelector('[data-forge-question]')).toBeNull();
    expect(host.querySelector('[data-forge-answered-question]')?.textContent).toContain('回到开发');
    expect(host.querySelector('[data-forge-adopt-pending]')).not.toBeNull();
  });

  it('keeps the question open and explains when the archive refuses the decision', async () => {
    const question = { question: '测试失败后去哪里？', recommendation: '回到开发' };
    forgeGetSpecMock.mockResolvedValue({ ...sampleSpec, revision: 5, openQuestions: [question] });
    recordAnswers.mockRejectedValue(new Error('revision conflict'));
    const submit = vi.fn().mockResolvedValue('accepted');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
    await until(() => !!button(host, '采用推荐'));
    await act(async () => button(host, '采用推荐')!.click());
    await until(() => !!host.querySelector('[role="alert"]'));
    expect(submit).not.toHaveBeenCalled();
    expect(host.querySelector('[data-forge-question]')).not.toBeNull();
    expect(host.querySelector('[data-forge-answered-question]')).toBeNull();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain('未能发送');
  });

  it('keeps a decision when its message cannot be sent and reports a busy conversation for the next one', async () => {
    const first = { question: 'How?', recommendation: 'Retry' };
    const second = { question: 'When?', recommendation: 'Now' };
    forgeGetSpecMock.mockResolvedValue({ ...sampleSpec, openQuestions: [first, second] });
    let settleSecond!: (result: string) => void;
    const submit = vi.fn().mockRejectedValueOnce(new Error('offline'))
      .mockReturnValueOnce(new Promise(resolve => { settleSecond = resolve; }))
      .mockResolvedValue('accepted');
    await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
    const adopt = () => act(async () => button(host, '采用推荐')!.click());
    await adopt();
    await until(() => !!host.querySelector('[role="alert"]'));
    // The archive kept the decision although the message failed; the other question stays open.
    expect(host.querySelectorAll('[data-forge-answered-question]')).toHaveLength(1);
    expect(host.querySelectorAll('[data-forge-question]')).toHaveLength(1);
    expect(host.querySelector('[role="alert"]')?.textContent).toContain('未能发送');
    expect(host.querySelector('[data-forge-adopt-pending]')).toBeNull();

    await adopt();
    expect(host.querySelector('[data-forge-adopt-pending]')).not.toBeNull();
    await act(async () => settleSecond('busy'));
    expect(submit).toHaveBeenCalledTimes(2);
    expect(host.querySelector('[data-forge-adopt-pending]')).toBeNull();
    expect(host.querySelector('[role="alert"]')).not.toBeNull();
  });

  it('reports an in-place template update instead of a created one', async () => {
    forgeGetSpecMock.mockResolvedValue(converged);
    forgeCompileMock.mockResolvedValue(savedUpdated);
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => button(host, '保存为工作流')?.disabled === false);
    await act(async () => button(host, '保存为工作流')?.click());
    await until(() => host.textContent?.includes('已更新原工作流模板') ?? false);
    expect(host.textContent).not.toContain('已创建');
  });

  it('localizes a command failure instead of printing the raw error', async () => {
    forgeGetSpecMock.mockResolvedValue(converged);
    forgeCompileMock.mockRejectedValue({ code: 'workspace.not-found', params: { projectId: 'project-a' } });
    await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
    await until(() => button(host, '保存为工作流')?.disabled === false);
    await act(async () => button(host, '保存为工作流')?.click());
    await until(() => host.querySelector('[role="alert"]') !== null);
    expect(host.textContent).not.toContain('workspace.not-found');
  });

  describe('automatic repair', () => {
    function pendingSubmission() {
      let acknowledge!: (result: 'accepted' | 'busy') => void;
      const submit = vi.fn((_prompt: string, _promptId?: string) => new Promise<'accepted' | 'busy'>(resolve => { acknowledge = resolve; }));
      return { submit, ack: (result: 'accepted' | 'busy') => acknowledge(result), id: () => submit.mock.lastCall![1]! };
    }

    it.each(['completed', 'cancelled', 'failed'] as const)('settles an early %s repair only after its acknowledgment', async outcome => {
      const send = pendingSubmission();
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValueOnce(repairable(1)).mockResolvedValueOnce(savedCreated);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send.submit} />));
      await act(async () => button(host, '保存为工作流')!.click());
      const terminal = { ...settled(outcome, true), promptId: send.id() };
      await act(async () => {
        settledListener!(terminal);
        settledListener!({ ...terminal, outcome: 'failed', promptId: 'previous' });
      });
      expect(forgeCompileMock).toHaveBeenCalledTimes(1);
      await act(async () => send.ack('accepted'));
      if (outcome === 'completed') {
        expect(forgeCompileMock).toHaveBeenCalledTimes(2);
        expect(host.querySelector('[data-forge-saved]')).not.toBeNull();
      } else {
        expect(button(host, '保存为工作流')).toBeDefined();
        expect(host.querySelector('[data-forge-repair-status]')?.textContent).toContain(outcome === 'cancelled' ? '被中断' : '执行失败');
      }
      await act(async () => settledListener!(terminal));
      expect(forgeCompileMock).toHaveBeenCalledTimes(outcome === 'completed' ? 2 : 1);
    });

    it('keeps post-save dependency refresh failures outside the completed repair loop', async () => {
      const candidate = { id: 'file', name: 'source.txt', kind: 'document', status: 'excluded', source: 'pack', via: [] };
      const decision = { candidateId: candidate.id, action: 'omit', purpose: 'unnecessary', usage: 'optional' };
      const preview = { ...converged, dependencyCandidates: [candidate], dependencyPlan: [decision] };
      forgeGetSpecMock.mockResolvedValueOnce({ ...preview, revision: 2 }).mockResolvedValueOnce({ ...preview, revision: 3 })
        .mockRejectedValueOnce({ code: 'workflow-dependency.changed', params: {} }).mockResolvedValueOnce({ ...preview, revision: 4 });
      forgeCompileMock.mockResolvedValueOnce(repairable(1)).mockResolvedValueOnce({ ...savedCreated, spec: { ...converged, revision: 4 } });
      const submit = vi.fn().mockResolvedValue('accepted');
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await act(async () => button(host, '保存为工作流')!.click());
      await act(async () => settledListener!(settled('completed', true, submit.mock.calls[0][1])));
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(3);
      expect(host.querySelector('[data-forge-repair-status]')).toBeNull();
      expect(host.querySelector('[data-forge-saved]')).toBeNull();
      await act(async () => host.querySelector<HTMLButtonElement>('[role="alert"] button')!.click());
      expect(host.querySelector('[data-forge-saved]')).not.toBeNull();
      expect(forgeCompileMock).toHaveBeenCalledTimes(2);
      expect(submit).toHaveBeenCalledTimes(1);
    });

    it('ignores previous turn terminals after acceptance and recompiles only its own turn', async () => {
      const send = pendingSubmission();
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValueOnce(repairable(1)).mockResolvedValueOnce(savedCreated);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send.submit} />));
      await act(async () => button(host, '保存为工作流')!.click());
      await act(async () => send.ack('accepted'));
      await act(async () => settledListener!({ ...settled('completed', true), promptId: 'previous' }));
      expect(forgeCompileMock).toHaveBeenCalledTimes(1);
      await act(async () => settledListener!({ ...settled('completed', true), promptId: send.id() }));
      expect(forgeCompileMock).toHaveBeenCalledTimes(2);
      expect(host.querySelector('[data-forge-saved]')).not.toBeNull();
    });

    it.each(['missing identity', 'incomplete reply'])('returns repair to the user on %s', async reason => {
      const send = pendingSubmission();
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValue(repairable(1));
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send.submit} />));
      await act(async () => button(host, '保存为工作流')!.click());
      await act(async () => send.ack('accepted'));
      await act(async () => settledListener!({
        ...settled('completed', false, reason === 'missing identity' ? null : send.id()),
        error: { code: 'forge/turn-unconfirmed', detail: '' },
      }));
      expect(host.querySelector('[data-forge-repair-status]')?.textContent).toContain('请在对话中确认草稿后重新编译');
      expect(button(host, '保存为工作流')?.disabled).toBe(false);
      expect(forgeCompileMock).toHaveBeenCalledTimes(1);
    });

    it('does not let duplicate or unrelated terminals supersede the repair archive read', async () => {
      const send = pendingSubmission();
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValueOnce(repairable(1)).mockResolvedValueOnce(savedCreated);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={send.submit} />));
      await act(async () => button(host, '保存为工作流')!.click());
      await act(async () => send.ack('accepted'));
      let complete!: (spec: ForgeSpecVm) => void;
      const archive = new Promise<ForgeSpecVm>(resolve => { complete = resolve; });
      forgeGetSpecMock.mockReturnValue(archive);
      const terminal = settled('completed', true, send.id());
      await act(async () => settledListener!(terminal));
      await act(async () => { settledListener!(terminal); settledListener!(settled('completed', true, 'previous')); });
      await act(async () => complete(converged));
      expect(forgeCompileMock).toHaveBeenCalledTimes(2);
      expect(forgeGetSpecMock).toHaveBeenCalledTimes(2); // initial read plus one post-repair read
      expect(host.querySelector('[data-forge-saved]')).not.toBeNull();
    });

    it('discards an aborted repair acknowledgment and a buffered terminal rejected as busy', async () => {
      const first = pendingSubmission(), second = pendingSubmission();
      const submit = vi.fn().mockImplementationOnce(first.submit).mockImplementationOnce(second.submit).mockResolvedValue('busy');
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValue(repairable(1));
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await act(async () => button(host, '保存为工作流')!.click());
      await act(async () => button(host, '停止修正')!.click());
      await act(async () => button(host, '保存为工作流')!.click());
      await act(async () => first.ack('accepted'));
      await act(async () => settledListener!({ ...settled('completed', true), promptId: first.id() }));
      expect(forgeCompileMock).toHaveBeenCalledTimes(2);
      await act(async () => settledListener!({ ...settled('completed', true), promptId: second.id() }));
      await act(async () => second.ack('busy'));
      expect(host.textContent).toContain('对话还在回复中');
      expect(forgeCompileMock).toHaveBeenCalledTimes(2);
    });
    it('sends the repair prompt through the conversation, waits for the turn, then recompiles', async () => {
      const submit = vi.fn().mockResolvedValue('accepted');
      const fixed: ForgeSpecVm = {
        ...converged,
        workflows: [{ ...converged.workflows![0], stages: [{ ...stage, goal: '<输入>需求\n<产出>代码\n<边界>不做部署\n<验收>测试通过' }, converged.workflows![0].stages[1]] }],
      };
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValueOnce(repairable(1)).mockResolvedValueOnce(savedCreated);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);

      await act(async () => button(host, '保存为工作流')?.click());

      // 修正提示词原样交给对话栏发出(首行可见,其余在隐藏区段内)。
      await until(() => submit.mock.calls.length === 1);
      expect(submit).toHaveBeenCalledWith(repairable(1).repairPrompt, expect.stringMatching(/^acp-prompt-/));
      expect(forgeCompileMock).toHaveBeenCalledTimes(1);
      await until(() => host.textContent?.includes('正在自动修正（第 1/3 轮）') ?? false);
      // 未解决的问题按草稿序号本地化列出;进行中只能停止,不能再点编译。
      expect(host.textContent).toContain('阶段「第 1 个阶段」的目标缺少「边界」');
      expect(button(host, '保存为工作流')).toBeUndefined();
      expect(button(host, '停止修正')).toBeTruthy();

      // 这一轮收口且带来了增量:存档已在后端更新,重读后用新存档重新编译。
      forgeGetSpecMock.mockResolvedValue(fixed);
      await act(async () => settledListener?.(settled('completed', true, submit.mock.lastCall![1])));
      await until(() => host.textContent?.includes('已创建 1 个工作流模板') ?? false);
      expect(forgeCompileMock).toHaveBeenLastCalledWith('project-a', fixed, { taskId: resource.taskId, taskUuid: resource.taskUuid }, 2);
      expect(host.textContent).not.toContain('正在自动修正');
      expect(host.textContent).not.toContain('以下问题尚未解决');
      expect(button(host, '停止修正')).toBeUndefined();
    });

    it('gives up after three repair rounds and keeps the remaining issues visible', async () => {
      const submit = vi.fn().mockResolvedValue('accepted');
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockReset();
      // 四次编译:前三次各触发一轮修正,第四次决定不再发第四轮;之后用户再编译回到第一轮。
      forgeCompileMock.mockResolvedValueOnce(repairable(1)).mockResolvedValueOnce(repairable(2))
        .mockResolvedValueOnce(repairable(3)).mockResolvedValueOnce(repairable(4))
        .mockResolvedValue(repairable(1));
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      await until(() => submit.mock.calls.length === 1);

      for (let round = 1; round <= 3; round += 1) {
        await act(async () => settledListener?.(settled('completed', true, submit.mock.lastCall![1])));
        await until(() => forgeCompileMock.mock.calls.length === round + 1);
      }
      await until(() => host.textContent?.includes('已自动修正 3 轮仍未通过') ?? false);

      // 三轮修正、四次编译(最后一次决定不再发第四轮)。
      expect(submit).toHaveBeenCalledTimes(3);
      expect(submit.mock.calls.map(([prompt]) => prompt.split('\n')[0])).toEqual([
        '编译未通过，正在修正 1/3', '编译未通过，正在修正 2/3', '编译未通过，正在修正 3/3',
      ]);
      expect(forgeCompileMock.mock.calls.map(([, , , attempt]) => attempt)).toEqual([1, 2, 3, 4]);
      expect(host.textContent).toContain('以下问题尚未解决');
      expect(button(host, '停止修正')).toBeUndefined();

      // 停止后用户再次编译:回路从起点重新开始(而不是卡在上一轮的标记上)。
      forgeCompileMock.mockResolvedValue(repairable(1));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      await until(() => submit.mock.calls.length === 4);
      expect(host.textContent).not.toContain('已自动修正 3 轮仍未通过');
    });

    it('hands the conversation back when the model returns open questions', async () => {
      const submit = vi.fn().mockResolvedValue('accepted');
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValueOnce(
        repairable(1, [{ code: 'forge/unresolved-questions', context: { items: '产物格式未定' } }]),
      );
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());

      await until(() => host.textContent?.includes('还有问题需要你来确认') ?? false);
      // 需要用户决定的问题不自动修:不发修正轮。
      expect(submit).not.toHaveBeenCalled();
      expect(host.textContent).toContain('还有问题待对话确认');
    });

    it('stops with a next step when the session is busy or the prompt is rejected', async () => {
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValue(repairable(1));
      const busy = vi.fn().mockResolvedValue('busy');
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={busy} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      await until(() => host.textContent?.includes('对话还在回复中') ?? false);
      expect(busy).toHaveBeenCalledTimes(1);

      await act(async () => root.render(null));
      // 没有对话栏可发(宿主未提供出口)时同样不空转。
      forgeCompileMock.mockResolvedValueOnce(repairable(1));
      await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      await until(() => host.textContent?.includes('修正请求没有发出去') ?? false);
    });

    it('stops on request and ignores the turn that finishes afterwards', async () => {
      const submit = vi.fn().mockResolvedValue('accepted');
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValue(repairable(1));
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      await until(() => button(host, '停止修正') !== undefined);

      await act(async () => button(host, '停止修正')?.click());
      expect(host.textContent).toContain('已停止自动修正');
      await act(async () => settledListener?.(settled('completed', true, submit.mock.lastCall![1])));
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 0));
      });
      expect(forgeCompileMock).toHaveBeenCalledTimes(1);
      expect(host.textContent).toContain('已停止自动修正');
    });

    it('does not recompile when the repair turn is cancelled or brings no delta', async () => {
      const submit = vi.fn().mockResolvedValue('accepted');
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValue(repairable(1));
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      await until(() => button(host, '停止修正') !== undefined);
      await act(async () => settledListener?.(settled('cancelled', false, submit.mock.lastCall![1])));
      await until(() => host.textContent?.includes('自动修正被中断') ?? false);

      await act(async () => root.render(null));
      await act(async () => root.render(<ForgePreviewPanel key="second" resource={resource} onSubmitPrompt={submit} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      await until(() => button(host, '停止修正') !== undefined);
      await act(async () => settledListener?.(settled('completed', false, submit.mock.lastCall![1])));
      await until(() => host.textContent?.includes('没有产生可用的调整') ?? false);
      expect(forgeCompileMock).toHaveBeenCalledTimes(2);
    });

    it('stops with a clear reason when the repair turn yields a delta that cannot be applied', async () => {
      // 真机回归：模型输出的增量 JSON 漏了右括号。后端带着原因收口，回路必须停下并
      // 说明“没有应用”——此前收口信号缺失，面板会永远停在“正在修正”。
      const submit = vi.fn().mockResolvedValue('accepted');
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValue(repairable(1));
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      await until(() => button(host, '停止修正') !== undefined);

      await act(async () => settledListener?.({
        ...settled('completed', false, submit.mock.lastCall![1]),
        error: { code: 'forge/invalid-spec', detail: 'EOF while parsing an object at line 20 column 0' },
      }));

      await until(() => host.textContent?.includes('增量格式有误') ?? false);
      expect(host.textContent).not.toContain('正在自动修正');
      expect(host.textContent).not.toContain('没有产生可用的调整');
      // 没有可重新编译的东西：不再调用 forge_compile，也不再自动发一轮。
      expect(forgeCompileMock).toHaveBeenCalledTimes(1);
      expect(submit).toHaveBeenCalledTimes(1);
      // 用户可以重新发起。
      await until(() => button(host, '保存为工作流')?.disabled === false);
    });

    it.each([['cancelled', '这一轮已取消'], ['failed', '这一轮生成失败']] as const)('explains a %s first turn without a repair or retry side effect', async (outcome, message) => {
      forgeGetSpecMock.mockResolvedValue(null);
      const submit = vi.fn();
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onSubmitPrompt={submit} />));
      await until(() => !!settledListener);
      await act(async () => settledListener?.(settled(outcome, false)));
      expect(host.querySelector('[role="alert"]')?.textContent).toContain(message);
      expect(submit).not.toHaveBeenCalled();
      expect(forgeCompileMock).not.toHaveBeenCalled();
    });

    it('distinguishes a rejected first delta from waiting and keeps the last blueprint on later failures', async () => {
      forgeGetSpecMock.mockResolvedValue(null);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
      await until(() => host.textContent?.includes('对话开始梳理流程') ?? false);
      const failed = { ...settled('completed', false), error: { code: 'forge/invalid-spec', detail: 'invalid JSON' } };
      await act(async () => settledListener?.(failed));
      expect(host.querySelector('[role="alert"]')?.textContent).toContain('增量格式有误');
      expect(host.textContent).not.toContain('对话开始梳理流程');
      forgeGetSpecMock.mockResolvedValue(converged);
      await act(async () => settledListener?.(settled('completed', true)));
      const graph = host.querySelector('[data-forge-spec-graph]');
      expect(graph).not.toBeNull();
      expect(host.querySelector('[data-forge-delta-notice]')).toBeNull();
      await act(async () => settledListener?.(failed));
      expect(host.querySelector('[data-forge-spec-graph]')).toBe(graph);
      expect(host.querySelector('[role="alert"]')?.textContent).toContain('增量格式有误');
    });

    it('keeps a committed blueprint visible when only the conversation title is stale', async () => {
      forgeGetSpecMock.mockResolvedValue(converged);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
      await until(() => !!settledListener);
      await act(async () => settledListener?.({ ...settled('completed', true), error: { code: 'forge/title-sync-pending', detail: '' } }));
      expect(host.querySelector('[role="alert"]')?.textContent).toContain('草稿已保存');
      expect(host.querySelector('[data-forge-spec-graph]')).not.toBeNull();
      expect(forgeCompileMock).not.toHaveBeenCalled();
      await act(async () => settledListener?.(settled('completed', true)));
      expect(host.querySelector('[data-forge-delta-notice]')).toBeNull();
    });

    it('surfaces an unapplied delta from an ordinary conversation turn', async () => {
      forgeGetSpecMock.mockResolvedValue(converged);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      expect(host.querySelector('[data-forge-delta-notice]')).toBeNull();

      // 回合正常结束但增量无法解析：预览不会更新，要说清楚原因。
      await act(async () => settledListener?.({
        ...settled('completed', false),
        error: { code: 'forge/invalid-spec', detail: 'EOF while parsing an object at line 20 column 0' },
      }));
      await until(() => host.querySelector('[data-forge-delta-notice]') !== null);
      expect(host.textContent).toContain('增量格式有误');

      // 之后一轮正常收口：提示消失。
      await act(async () => settledListener?.(settled('completed', true)));
      await until(() => host.querySelector('[data-forge-delta-notice]') === null);
    });

    it('keeps a committed save visible if the separate library refresh was unavailable', async () => {
      forgeGetSpecMock.mockResolvedValue(converged);
      forgeCompileMock.mockResolvedValue({ ...savedCreated, templates: null });
      const refresh = vi.fn();
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onWorkflowTemplatesChange={refresh} />));
      await until(() => button(host, '保存为工作流')?.disabled === false);
      await act(async () => button(host, '保存为工作流')?.click());
      expect(button(host, '试运行第一步')?.disabled).toBe(false);
      expect(refresh).not.toHaveBeenCalled();
      expect(forgeCompileMock).toHaveBeenCalledTimes(1);
    });

    it('reopens a published member with its reviewed trial without publishing or running again', async () => {
      const workflow = { ...converged.workflows![0], id: 'order' };
      forgeGetSpecMock.mockResolvedValue({ ...converged, workflows: [workflow], revision: 4,
        publications: { order: { state: 'published', templateId: trial.templateId, trial } } });
      const view = vi.fn();
      await act(async () => root.render(<ForgePreviewPanel resource={resource} onViewWorkflow={view} />));
      await until(() => !!host.querySelector('[data-forge-publication="published"]'));
      expect(button(host, '保存为工作流')).toBeUndefined();
      expect(button(host, '试运行第一步')?.disabled).toBe(false);
      await act(async () => button(host, '查看工作流')?.click());
      expect(view).toHaveBeenCalledWith(trial.templateId);
      expect(button(host, '另存为新工作流')?.disabled).toBe(false);
      expect(forgeStartTrialMock).not.toHaveBeenCalled();
      expect(forgeCompileMock).not.toHaveBeenCalled();
    });

    it('shows per-member publication states and keeps half-published distinct from published', async () => {
      const first = { ...converged.workflows![0], id: 'wf-first', name: '流程甲' };
      const second = { ...converged.workflows![0], id: 'wf-second', name: '流程乙' };
      const draft = { ...converged, revision: 3, name: null, workflows: [first, second] };
      forgeGetSpecMock.mockResolvedValue(draft);
      await act(async () => root.render(<ForgePreviewPanel resource={resource} />));
      await until(() => host.querySelectorAll('[data-forge-publication]').length === 2);
      // 没有投影键：按未发布兜底，不把「模板存在」当已发布。
      expect(host.querySelector('[data-forge-publication="unpublished"]')).not.toBeNull();
      expect(host.querySelector('[data-forge-publication="published"]')).toBeNull();

      const partial = {
        ...draft,
        revision: 4,
        publications: { 'wf-first': { state: 'published', templateId: 'wf-1' }, 'wf-second': { state: 'unpublished' } },
      };
      forgeGetSpecMock.mockResolvedValue(partial);
      await act(async () => settledListener?.(settled('completed', true)));
      await until(() => host.querySelector('[data-forge-publication="published"]') !== null);
      expect(host.querySelectorAll('[data-forge-publication="published"]')).toHaveLength(1);
      expect(host.querySelectorAll('[data-forge-publication="unpublished"]')).toHaveLength(1);

      // 半发布回执：pending 不伪装成 published，也不触发任何写操作。
      const pending = {
        ...partial,
        revision: 5,
        publications: { 'wf-first': { state: 'published', templateId: 'wf-1' }, 'wf-second': { state: 'pending' } },
      };
      forgeGetSpecMock.mockResolvedValue(pending);
      await act(async () => settledListener?.(settled('completed', true)));
      await until(() => host.querySelector('[data-forge-publication="pending"]') !== null);
      expect(forgeCompileMock).not.toHaveBeenCalled();
      expect(confirmGeneration).not.toHaveBeenCalled();

      // 旧证据不足：unverified 与未发布分开展示。
      const unverified = {
        ...partial,
        revision: 6,
        publications: { 'wf-first': { state: 'unverified' }, 'wf-second': { state: 'unverified' } },
      };
      forgeGetSpecMock.mockResolvedValue(unverified);
      await act(async () => settledListener?.(settled('completed', true)));
      await until(() => host.querySelectorAll('[data-forge-publication="unverified"]').length === 2);
    });
  });
});

describe('ConversationRunWorkspaceResourcePanel (forge-preview memo boundary)', () => {
  let host: HTMLDivElement;
  let root: Root;

  const run: ConversationRunVm = {
    projectId: 'project-a',
    taskId: 'task-001',
  taskUuid: 'uuid-original',
    runId: 'run-1',
    runMode: 'direct',
    sessionTree: { rounds: [], selectedSessionKey: null },
    activeSessions: [],
    inputAttachments: [],
    workflowStatus: 'valid',
    workflowValid: true,
    workflowGraph: { nodes: [], edges: [], groups: [] },
    resumable: false,
    scheduledTaskId: null,
  } as unknown as ConversationRunVm;

  beforeEach(() => {
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
    graphViewRender.count = 0;
    forgeGetSpecMock.mockReset();
    forgeCompileMock.mockReset();
    forgeGetSpecMock.mockResolvedValue(converged);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  /**
   * 预览 Tab 挂在按 run 重渲染的宿主里:对话流式期间 run 快照不断更新,但预览只订阅
   * 轮次收口事件,不应跟着每条流式更新重渲染。宿主因 run 变化重渲染时,预览子树零提交。
   */
  it('does not re-render the preview subtree when the host re-renders on an unrelated run update', async () => {
    const onForgeTrialSessionStarted = vi.fn();
    const onForgePrompt = vi.fn();
    const props = { agentRegistry: null, onForgeTrialSessionStarted, onForgePrompt };
    await act(async () => root.render(<ConversationRunWorkspaceResourcePanel resource={resource} run={run} {...props} />));
    await until(() => graphViewRender.count > 0);
    const baseline = graphViewRender.count;
    expect(baseline).toBeGreaterThan(0);

    // 同一会话的流式更新:新的 run 快照,预览的输入没有变化。
    const streamed = { ...run, lastActivityAt: '2026-11-24T10:00:01Z' };
    await act(async () => root.render(<ConversationRunWorkspaceResourcePanel resource={resource} run={streamed} {...props} />));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(graphViewRender.count).toBe(baseline);

    // 对照:预览真正依赖的输入变化时照常重渲染(计数器有效)。
    const registry = { agents: [] } as unknown as AgentRegistryVm;
    await act(async () => root.render(<ConversationRunWorkspaceResourcePanel resource={resource} run={streamed} agentRegistry={registry} onForgeTrialSessionStarted={onForgeTrialSessionStarted} onForgePrompt={onForgePrompt} />));
    expect(graphViewRender.count).toBe(baseline + 1);
  });

  it('locates the first question once per explicit request and not on refreshes', async () => {
    HTMLElement.prototype.scrollIntoView ??= () => {};
    const spec = { ...sampleSpec, openQuestions: ['目标数据库未定？', '缓存策略未定？'] };
    forgeGetSpecMock.mockResolvedValue(spec);
    let focusCalls = 0;
    const section = host.querySelector.bind(host);
    const spy = vi.spyOn(HTMLElement.prototype, 'focus').mockImplementation(function (this: HTMLElement) {
      if (this === host.querySelector('[data-forge-question]')) focusCalls += 1;
    });
    // 面板带宿主 session 渲染:显式请求经 session.requestQuestionFocus 发出。
    const readSummary = vi.fn(async () => ({ revision: 1, openQuestionCount: 2 }));
    function Harness() {
      const input = useMemo(() => ({
        projectId: resource.projectId, taskId: resource.taskId, taskUuid: resource.taskUuid,
        key: resource.key, readSpecSummary: readSummary,
      }), []);
      const session = useForgePreviewSession(input, { keyedScope: resource.key, active: true });
      return <>
        <button type="button" data-request-focus onClick={() => session.requestQuestionFocus()}>focus</button>
        <ForgePreviewPanel resource={resource} session={session} />
      </>;
    }
    await act(async () => root.render(<Harness />));
    await until(() => section('[data-forge-question]') !== null);
    expect(focusCalls).toBe(0);
    await act(async () => host.querySelector<HTMLButtonElement>('[data-request-focus]')!.click());
    expect(focusCalls).toBe(1);
    // 同一请求水位内重复渲染（spec 重新读取/刷新）不重复抢焦点。
    await act(async () => { settledListener?.(settled('completed', false)); });
    forgeGetSpecMock.mockResolvedValue({ ...spec, openQuestions: ['目标数据库未定？'] });
    await act(async () => { settledListener?.(settled('completed', true)); });
    await until(() => host.querySelectorAll('[data-forge-question]').length === 1);
    expect(focusCalls).toBe(1);
    // 第二次显式请求再次定位一次。
    await act(async () => host.querySelector<HTMLButtonElement>('[data-request-focus]')!.click());
    expect(focusCalls).toBe(2);
    spy.mockRestore();
  });
});
