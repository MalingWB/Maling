/** @vitest-environment jsdom */
import { act, type ComponentProps, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { App } from '@/App';
import { browserApi } from '@/api/browser';
import { desktopApi } from '@/api/desktop';
import { ForgePreviewPanel } from '@/components/workspace/ForgePreviewPanel';
import type { ConversationRunPage } from '@/pages/ConversationRunPage';
import { mockErrorBlockedConversationRun } from '@/mockData';

const ipc = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({ ...await original<typeof import('@tauri-apps/api/core')>(), invoke: ipc }));
vi.mock('@/components/Shell', () => ({ Shell: ({ children }: { children: ReactNode }) => <>{children}</> }));
vi.mock('@/components/acp/ACPChatDialog', () => ({ configureAcpResourceCacheSessionCount: vi.fn() }));
vi.mock('@/components/GraphView', () => ({ GraphView: () => null }));
vi.mock('@/lib/use-intervention-notifications', () => ({ useInterventionNotifications: vi.fn() }));
vi.mock('@/lib/use-scheduled-notifications', () => ({ useScheduledNotifications: vi.fn() }));
vi.mock('@/components/scheduled-tasks/useScheduledRuntimeSettings', () => ({ prefetchScheduledRuntimeSettings: vi.fn() }));
vi.mock('@/components/settings/useImSettings', () => ({ prefetchImSettings: vi.fn() }));
// Mount the real trial button inside App's actual page/start/navigation boundary.
vi.mock('@/pages/ConversationRunPage', () => ({ ConversationRunPage: ({ run, onForgeTrialSessionStarted }: ComponentProps<typeof ConversationRunPage>) => run.taskId === 'forge-task'
  ? <ForgePreviewPanel resource={{ kind: 'forge-preview', taskUuid: run.taskUuid!, key: 'preview', scopeKey: 'scope', title: '', attention: false, projectId: run.projectId, taskId: run.taskId }} onTrialSessionStarted={onForgeTrialSessionStarted} />
  : <output>{`${run.projectId}/${run.taskId}/${run.runId}`}</output> }));

afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it.each([false, true])('sends the rendered stage baseline through desktop IPC and refreshes a conflict ($0)', async conflict => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const taskUuid = 'stage-edit-instance', projectId = 'owner', taskId = 'task-1';
  const stage = { id: 'check', role: 'dev', goal: 'Review', outputKind: 'none', onFailure: { goto: 'fix' }, manualCheck: false };
  const spec = { specVersion: '0.1', revision: 1, name: 'Draft', intent: 'Review', workflows: [{ id: 'w', name: 'Draft', stages: [stage, { ...stage, id: 'fix', onFailure: 'end' }] }], openQuestions: [], sourceSkills: [] };
  const expected = { revision: spec.revision, onFailure: stage.onFailure, manualCheck: stage.manualCheck };
  let archive = spec;
  ipc.mockReset().mockImplementation(async (name, args) => {
    if (name === 'forge_get_spec') return archive;
    if (conflict && args.expected) throw { code: 'forge/revision-conflict', params: { expected: 1, actual: 2 } };
    archive = { ...spec, revision: 3, name: 'Updated draft' };
    return archive;
  });
  vi.spyOn(browserApi, 'forgeGetSpec').mockImplementation(desktopApi.forgeGetSpec);
  vi.spyOn(browserApi, 'forgeSetStageFailure').mockImplementation(desktopApi.forgeSetStageFailure);
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  try {
    await act(async () => root.render(<ForgePreviewPanel resource={{ kind: 'forge-preview', key: 'edit', title: '', scopeKey: 's', attention: false, projectId, taskId, taskUuid }} />));
    if (conflict) archive = { ...spec, revision: 2, name: 'Concurrent edit', workflows: [{ ...spec.workflows[0], stages: [{ ...stage, onFailure: 'end' }, spec.workflows[0].stages[1]] }] };
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-stage-failure="check"] [role="checkbox"]')!.click());
    expect(ipc.mock.calls).toEqual([
      ['forge_get_spec', { projectId, taskId, taskUuid }],
      ['forge_set_stage_failure', { projectId, taskId, taskUuid, stageId: 'check', onFailure: { goto: 'fix', continueSession: true }, expected }],
      ...(conflict ? [['forge_get_spec', { projectId, taskId, taskUuid }]] : []),
    ]);
    expect(host.querySelector('[data-forge-workflow-name]')?.textContent).toBe(conflict ? 'Concurrent edit' : 'Updated draft');
    if (conflict) expect(host.querySelector('[role=alert]')?.textContent).toContain('核对最新内容');
  } finally { await act(async () => root.unmount()); host.remove(); }
});

it('encodes the captured locator for every preview IPC, while detached compile remains distinct', async () => {
  ipc.mockReset().mockResolvedValue(undefined);
  const projectId = 'owner', taskId = 'task-1', taskUuid = 'original-instance';
  const spec = { specVersion: '0.1', intent: '', sourceSkills: [], openQuestions: [], workflows: [] };
  const copy = { workflowId: 'wf', name: 'Copy' };
  await desktopApi.forgeGetSpec(projectId, taskId, taskUuid);
  await desktopApi.forgeCompile(projectId, spec, { taskId, taskUuid });
  await desktopApi.forgeCompile(projectId, spec, { taskId, taskUuid }, 1, copy);
  const expected = { revision: 2, onFailure: 'retry' as const, manualCheck: false };
  await desktopApi.forgeSetStageFailure(projectId, taskId, 's1', 'end', taskUuid, expected);
  await desktopApi.forgeCompile(projectId, spec);
  expect(ipc.mock.calls).toEqual([
    ['forge_get_spec', { projectId, taskId, taskUuid }],
    ['forge_compile', { projectId, spec, taskId, taskUuid, repairAttempt: 1, copy: undefined }],
    ['forge_compile', { projectId, spec, taskId, taskUuid, repairAttempt: 1, copy }],
    ['forge_set_stage_failure', { projectId, taskId, taskUuid, stageId: 's1', onFailure: 'end', expected }],
    ['forge_compile', { projectId, spec, taskId: null, taskUuid: null, repairAttempt: 1, copy: undefined }],
  ]);
});

it.each([
  { pause: null, canStart: true, stale: false, recycle: true },
  { pause: null, canStart: true, stale: false },
  { pause: null, canStart: false, stale: false },
  { pause: 'create', canStart: true, stale: false },
  { pause: 'create', canStart: true, stale: true },
  { pause: 'start', canStart: true, stale: false },
  { pause: 'start', canStart: false, stale: false },
])('starts the created task once and navigates only while its source is current ($pause, $canStart, $stale, recycled=$recycle)', async ({ pause, canStart, stale, recycle }) => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', vi.fn(() => ({ matches: false, addEventListener() {}, removeEventListener() {} })));
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const owner = 'project-owner', other = 'project-default', taskId = 'task-shared';
  const tasks = new Map([[other, new Map([[taskId, [] as string[]]])], [owner, new Map<string, string[]>()]]);
  let currentUuid = 'created-trial-instance';
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  ipc.mockClear().mockImplementation(async (name, args) => {
    const pid = args.projectId ?? other;
    const project = tasks.get(pid)!;
    if (name === 'forge_start_trial') {
      if (pause === 'create') await gate;
      if (stale) throw { code: 'forge/stale-trial', params: { current: { templateId: 'workflow', revision: 'review-B', group: null } } };
      project.set(taskId, []);
      const receipt = { projectId: pid, taskId, taskUuid: currentUuid, title: 'Trial' };
      if (recycle) currentUuid = 'recycled-instance';
      return receipt;
    }
    if (name === 'start_run' || name === 'forge_launch_trial') {
      if (name === 'forge_launch_trial' && args.taskUuid !== currentUuid) throw { code: 'conversation.task-not-found', params: {} };
      if (pause === 'start') await gate;
      if (!canStart) throw new Error('synthetic-start-failure');
      const id = `run-${pid}`;
      project.get(args.taskId)!.push(id);
      return { id, taskId: args.taskId };
    }
    throw new Error(`Unexpected command ${name}`);
  });
  // Keep the public API and both desktop IPC encoders; no real runtime or user state.
  vi.spyOn(browserApi, 'forgeStartTrial').mockImplementation(desktopApi.forgeStartTrial);
  vi.spyOn(browserApi, 'forgeLaunchTrial').mockImplementation(desktopApi.forgeLaunchTrial);
  vi.spyOn(browserApi, 'getConversationSidebarBootstrap').mockResolvedValue({
    workspaces: [other, owner].map(projectId => ({ projectId, workspacePath: `C:/${projectId}`, name: projectId })),
    preferences: {}, lastActiveWorkspaceId: other, pinRefs: [],
  });
  vi.spyOn(browserApi, 'getConversationRun').mockImplementation(async (projectId, taskId, runId) => ({
    ...structuredClone(mockErrorBlockedConversationRun), projectId: projectId!, taskId, taskUuid: projectId === owner && taskId === 'task-shared' ? currentUuid : `instance-${taskId}`, runId,
  }));
  vi.spyOn(browserApi, 'forgeGetSpec').mockResolvedValue({
    specVersion: '0.1', revision: 1, name: 'Trial', intent: 'sample requirement', sourceSkills: [], openQuestions: [],
    workflows: [{ name: 'Trial', stages: [{ id: 'first', role: 'dev', goal: 'check', outputKind: 'none', onFailure: 'end', manualCheck: false }] }],
  });
  vi.spyOn(browserApi, 'forgeCompile').mockResolvedValue({ status: 'saved', trial: { templateId: 'workflow', revision: 'review-A', group: null }, templateIds: ['workflow'], createdCount: 1, updatedCount: 0,
    templates: { version: '0.1', lastUsedTemplateId: 'workflow', lastCreatedWorkflow: null, templates: [] } });
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  try {
    window.history.replaceState(null, '', `/chat/projects/${owner}/tasks/forge-task/runs/source`);
    await act(async () => root.render(<App />));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-save]')!.click());
    await act(async () => host.querySelector<HTMLButtonElement>('[data-forge-saved] button')!.click());
    expect(ipc).toHaveBeenCalledWith('forge_start_trial', { projectId: owner, templateId: 'workflow', revision: 'review-A', intent: 'sample requirement', taskId: 'forge-task', taskUuid: 'instance-forge-task', draftRevision: 1 });
    if (recycle) {
      expect(tasks.get(owner)!.get(taskId)).toEqual([]);
      expect(window.location.pathname).toBe(`/chat/projects/${owner}/tasks/forge-task/runs/source`);
      return;
    }
    if (pause) {
      const nextPath = `/chat/projects/${other}/tasks/${taskId}/runs/other-run`;
      await act(async () => {
        window.history.pushState({}, '', nextPath);
        window.dispatchEvent(new PopStateEvent('popstate'));
      });
      expect(host.querySelector('output')?.textContent).toBe(`${other}/${taskId}/other-run`);
      await act(async () => release());
      expect(tasks.get(owner)!.get(taskId)).toEqual(stale ? undefined : canStart ? [`run-${owner}`] : []);
      expect(ipc.mock.calls.map(([name]) => name)).toEqual(stale ? ['forge_start_trial'] : ['forge_start_trial', 'forge_launch_trial']);
      expect(tasks.get(other)!.get(taskId)).toEqual([]);
      expect(window.location.pathname).toBe(nextPath);
      expect(host.querySelector('output')?.textContent).toBe(`${other}/${taskId}/other-run`);
      expect(document.body.textContent).not.toContain('synthetic-start-failure');
      expect(document.body.textContent).not.toContain('重新确认');
      return;
    }
    expect(tasks.get(other)!.get(taskId)).toEqual([]);
    if (!canStart) {
      expect(tasks.get(owner)!.get(taskId)).toEqual([]);
      expect(window.location.pathname).toBe(`/chat/projects/${owner}/tasks/forge-task/runs/source`);
      expect(document.body.textContent).toContain('synthetic-start-failure');
      return;
    }
    expect(tasks.get(owner)!.get(taskId)).toEqual([`run-${owner}`]);
    expect(window.location.pathname).toBe(`/chat/projects/${owner}/tasks/${taskId}/runs/run-${owner}`);
    expect(host.querySelector('output')?.textContent).toBe(`${owner}/${taskId}/run-${owner}`);
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
});
