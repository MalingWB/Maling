/** @vitest-environment jsdom */
import { act, useImperativeHandle, type Ref } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ConversationRunPage } from '@/pages/ConversationRunPage';
import { RightWorkspaceProvider, createConversationWorkspaceScope, useRightWorkspace } from '@/components/workspace/right-workspace-context';
import type { ForgeTurnSettledEventVm } from '@/api/client';
import { mockErrorBlockedConversationRun } from '@/mockData';
import type { ForgeCompileOutcomeVm, ForgeSpecVm } from '@/types';
import '@/i18n';

const api = vi.hoisted(() => ({ read: vi.fn(), summary: vi.fn(), compile: vi.fn(), confirm: vi.fn(), review: vi.fn(), submit: vi.fn(), listen: vi.fn() }));
vi.mock('@/api', async original => ({ ...await original<typeof import('@/api')>(), forgeGetSpec: api.read, forgeGetSpecSummary: api.summary, forgeCompile: api.compile, forgeConfirmGeneration: api.confirm, forgeReviewDependencies: api.review, subscribeForgeTurnSettled: api.listen }));
vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));
vi.mock('@/components/acp/ACPChatDialog', () => ({
  ACPChatDialog: ({ ref }: { ref: Ref<unknown> }) => { useImperativeHandle(ref, () => ({ submitPrompt: api.submit })); return null; },
  createAcpEventWindowCacheKey: () => 'window', hasHydratedAcpSessionContent: () => true,
}));
const run = { ...mockErrorBlockedConversationRun, origin: 'forge' as const, runMode: 'direct' as const };
const scope = createConversationWorkspaceScope(run);
const previewKey = `forge-preview:${run.projectId}:${run.taskId}:${run.taskUuid}`;
// Use the real run host, resource registry, panel, and tab transitions. Only chat/IPC are test boundaries.
function WorkspaceOutlet() {
  const w = useRightWorkspace();
  const tab = w.tabs.find(t => t.key === w.activeTabKey);
  return <><button data-other onClick={() => void w.openResource({ kind: 'workflow-view', key: 'other', scopeKey: scope.key,
    attention: false, title: 'Other', locator: run })} /><button data-preview onClick={() => void w.activateTab(previewKey)} />
    <button data-hide-pane onClick={() => void w.closeWorkspace()} />
    {tab?.kind === 'forge-preview' && w.requestedOpen ? w.renderResource(tab) : null}</>;
}
const draft: ForgeSpecVm = { specVersion: '0.1', revision: 1, name: 'Archive', intent: 'test', sourceSkills: [], openQuestions: [],
  workflows: [{ id: 'w', name: 'W', stages: [{ id: 's', role: 'dev', goal: 'do', outputKind: 'none', manualCheck: false, onFailure: 'end' }] }] };
const repairable: ForgeCompileOutcomeVm = { status: 'repairable', errors: [], repairPrompt: 'Repair the reviewed draft' };
const saved: ForgeCompileOutcomeVm = { status: 'saved', templateIds: ['w'], createdCount: 1, updatedCount: 0,
  templates: { version: '0.1', lastUsedTemplateId: null, lastCreatedWorkflow: null, templates: [] }, trial: { templateId: 'w', revision: 'r', group: null } };
let host: HTMLDivElement, root: ReturnType<typeof createRoot>;
let emit: ((e: ForgeTurnSettledEventVm) => void) | undefined;
const finish = (id: string) => emit?.({ projectId: run.projectId, taskId: run.taskId, taskUuid: run.taskUuid!, runId: run.runId,
  roundId: 'round-001', nodeId: 'dev', attemptId: 'attempt-001', promptId: id, outcome: 'completed', specUpdated: true });
const published = vi.fn();
beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  vi.resetAllMocks();
  api.read.mockResolvedValue(draft); api.summary.mockResolvedValue({ revision: 1, openQuestionCount: 0 });
  api.submit.mockResolvedValue('accepted');
  api.listen.mockImplementation(async (listener) => { emit = listener; return () => { if (emit === listener) emit = undefined; }; });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
  await act(async () => root.render(<RightWorkspaceProvider scope={scope}><ConversationRunPage run={run} taskTitle="Forge" appConfig={{ turnFiles: {} } as never}
    agentRegistry={null} onRerun={vi.fn()} onEditWorkflow={vi.fn()} onSelectSession={vi.fn()} onWorkflowTemplatesChange={published}
    followMode="manual" initialSessionTreeExpansion={{}} onSessionTreeExpansionChange={vi.fn()} /><WorkspaceOutlet /></RightWorkspaceProvider>));
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); });
const click = (selector: string) => act(async () => { const button = host.querySelector<HTMLButtonElement>(selector); expect(button?.disabled).toBe(false); button!.click(); });

it.each(['saved', 'repairable'] as const)('delivers the first %s compile receipt to its host after the preview unmounts', async result => {
  let release!: (outcome: ForgeCompileOutcomeVm) => void;
  api.compile.mockReturnValueOnce(new Promise(resolve => { release = resolve; })).mockResolvedValueOnce(saved);
  await click('[data-forge-save]'); expect(api.compile).toHaveBeenCalledTimes(1);
  await click('[data-other]'); expect(host.querySelector('[data-forge-save]')).toBeNull();
  await act(async () => release(result === 'saved' ? saved : repairable));
  if (result === 'repairable') {
    expect(api.submit).toHaveBeenCalledTimes(1);
    await act(async () => finish(api.submit.mock.calls[0][1]));
    expect(api.compile).toHaveBeenCalledTimes(2);
  }
  expect(published).toHaveBeenCalledExactlyOnceWith(saved.templates);
  await click('[data-preview]'); expect(host.querySelector('[data-forge-saved]')).not.toBeNull();
});

it('delivers the confirmation IPC receipt after a tab switch and releases the write gate on settlement', async () => {
  const plan = { ...draft, revision: 2, consensus: 'Plan' };
  api.read.mockResolvedValue(plan); await act(async () => finish('proposal'));
  let release!: (value: ForgeSpecVm) => void;
  api.confirm.mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
  await click('[data-forge-confirm]'); await click('[data-other]');
  await act(async () => release({ ...plan, revision: 3 })); expect(api.submit).toHaveBeenCalledTimes(1);
  api.read.mockResolvedValue({ ...draft, revision: 4 });
  await act(async () => finish(api.submit.mock.calls[0][1])); await click('[data-preview]');
  expect(host.querySelector<HTMLButtonElement>('[data-forge-save]')?.disabled).toBe(false);
});

it('releases the save gate when dependency review commits outside the preview', async () => {
  const candidate = { id: 'dep', kind: 'cli', name: 'verify', source: 'pack', status: 'external', via: ['build'] };
  const decision = { candidateId: candidate.id, action: 'external', stageId: 's', purpose: 'verify', usage: 'optional' };
  const plan = { ...draft, revision: 2, dependencyCandidates: [candidate], dependencyPlan: [decision] };
  api.read.mockResolvedValue(plan); await act(async () => finish('new-material'));
  let release!: (value: unknown) => void;
  api.review.mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
  for (const selector of ['[data-forge-dependencies] button', '[data-dependency-edit]', '[data-dependency-required]', '[data-dependency-approve]', '[data-dependency-apply]']) await click(selector);
  expect(api.review).toHaveBeenCalledTimes(1); await click('[data-other]');
  const updated = { ...plan, revision: 3, dependencyPlan: [{ ...decision, usage: 'required' }] };
  api.read.mockResolvedValue(updated); await act(async () => release(updated)); await click('[data-preview]');
  expect(host.querySelector<HTMLButtonElement>('[data-forge-save]')?.disabled).toBe(false);
});

it.each([false, true])('does not send stale first-compile instructions after a hidden commit (summary still in flight: %s)', async pendingSummary => {
  let release!: (outcome: ForgeCompileOutcomeVm) => void;
  api.compile.mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
  await click('[data-forge-save]'); await click('[data-other]');
  const newer = { revision: 2, openQuestionCount: 1 };
  let publish!: (value: typeof newer) => void;
  if (pendingSummary) api.summary.mockReturnValueOnce(new Promise(resolve => { publish = resolve; }));
  else api.summary.mockResolvedValueOnce(newer);
  api.read.mockResolvedValue({ ...draft, revision: 2, openQuestions: ['New decision'] });
  await act(async () => finish('user-edit'));
  await act(async () => release(repairable));
  expect(api.submit).not.toHaveBeenCalled();
  if (pendingSummary) await act(async () => publish(newer));
  expect(api.submit).not.toHaveBeenCalled();
  await click('[data-preview]'); expect(host.textContent).toContain('New decision');
});

it.each(['[data-other]', '[data-hide-pane]'])('refreshes just the summary when a turn settles outside the preview (%s)', async hide => {
  await click(hide); api.read.mockClear(); api.summary.mockClear();
  await act(async () => finish('ordinary-turn'));
  expect(api.summary).toHaveBeenCalledExactlyOnceWith(run.projectId, run.taskId, run.taskUuid);
  expect(api.read).not.toHaveBeenCalled();
});

it('reconciles a publication already in flight when the user stops further repairs', async () => {
  let release!: (outcome: ForgeCompileOutcomeVm) => void;
  api.compile.mockResolvedValueOnce(repairable).mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
  await click('[data-forge-save]');
  await act(async () => finish(api.submit.mock.calls[0][1]));
  expect(api.compile).toHaveBeenCalledTimes(2);
  await act(async () => [...host.querySelectorAll('button')].find(b => b.textContent?.includes('停止修正'))!.click());
  api.read.mockResolvedValue({ ...draft, revision: 3, publications: { w: { state: 'published', templateId: 'w', trial: saved.trial } } });
  await act(async () => release(saved));
  expect(host.querySelector('[data-forge-publication="published"]')).not.toBeNull();
  expect(host.querySelector('[data-forge-save]')).toBeNull();
  expect(api.submit).toHaveBeenCalledTimes(1);
  expect(api.compile).toHaveBeenCalledTimes(2);
});

it('a stopped repair never recompiles on late submission or settlement, even after reopening the preview', async () => {
  let accept!: (value: string) => void;
  api.compile.mockResolvedValue(repairable); api.submit.mockReturnValueOnce(new Promise(resolve => { accept = resolve; }));
  await click('[data-forge-save]'); expect(api.submit).toHaveBeenCalledTimes(1);
  const id = api.submit.mock.calls[0][1];
  await act(async () => [...host.querySelectorAll('button')].find(b => b.textContent?.includes('停止修正'))!.click());
  await click('[data-other]'); await act(async () => { finish(id); accept('accepted'); });
  await click('[data-preview]'); expect(host.querySelector('[data-forge-repair-status]')?.textContent).toContain('已停止自动修正');
  expect(api.compile).toHaveBeenCalledTimes(1); expect(api.submit).toHaveBeenCalledTimes(1); expect(published).not.toHaveBeenCalled();
});
