/** @vitest-environment jsdom */
import { act } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import { mockAgentRegistry } from '@/mockData';
import i18n from '@/i18n';
import type { GitBranchPickerSnapshotVm, MulticaAutoExecuteSettingsVm, MulticaAutoProjectConfigVm } from '@/types';
import { absent, byId, click, deferred, options, page, reads, renderPage, scope, select } from './remote-task-board-fixture';

const entry: MulticaAutoProjectConfigVm = {
  workspaceId: scope.workspaceId, remoteProjectId: 'cloud:p1', enabled: true,
  projectId: 'local', baseBranch: 'main', direct: { agentType: 'claude-acp', permissionMode: 'ask' },
};
const settings = { concurrency: 2, projects: [{ ...entry, workspaceId: 'foreign', enabled: false }, entry] };
const snapshot: GitBranchPickerSnapshotVm = {
  workspacePath: '/local', revision: 'r1', currentBranch: 'main', dirtyFileCount: 1, lock: { locked: false },
  branches: ['main', 'release'].map(name => ({ name, targetOid: 'oid', checkedOutWorktreePaths: [] })),
};
const disabled = (id: string) => (byId(id) as HTMLButtonElement).disabled;

beforeEach(() => {
  reads.getRemoteTaskOptions.mockImplementation(async query => ({ ...query, registrationId: page.registrationId, nextCursor: null,
    items: query.projectId ? [] : [{ id: 'cloud:p1', name: 'Billing' }, { id: 'cloud:p2', name: 'Shipping' }] }));
  reads.getMulticaAutoExecuteSettings.mockResolvedValue(settings);
  reads.getConversationWorkspaces.mockResolvedValue([{ projectId: 'local', name: 'Local', workspacePath: '/local' },
    { projectId: 'other', name: 'Other', workspacePath: '/other' }]);
  reads.getAgentRegistry.mockResolvedValue(mockAgentRegistry);
  reads.getGitBranchPickerSnapshot.mockResolvedValue(snapshot);
});

describe('remote auto-run settings', () => {
  it('opens a single sheet on demand, scoped to the board project, and only reads the selected workspace', async () => {
    const request = deferred<MulticaAutoExecuteSettingsVm>();
    reads.getMulticaAutoExecuteSettings.mockReturnValueOnce(request.promise);
    await renderPage(true);
    expect(reads.getMulticaAutoExecuteSettings).not.toHaveBeenCalled();
    expect(reads.getAgentRegistry).not.toHaveBeenCalled();
    await select('remote-board-project', 'Billing');
    await click(byId('remote-auto-settings'));
    expect(byId('remote-auto-sheet').textContent).toContain(i18n.t('remote.auto.loading'));
    expect(byId('remote-auto-sheet').querySelectorAll('.overflow-y-auto')).toHaveLength(1);
    expect(reads.getGitBranchPickerSnapshot).not.toHaveBeenCalled();
    await act(async () => request.resolve(settings));
    expect(reads.getMulticaAutoExecuteSettings).toHaveBeenCalledTimes(1);
    expect(reads.getGitBranchPickerSnapshot).toHaveBeenCalledExactlyOnceWith('local', '/local');
    expect(byId('remote-auto-enabled').getAttribute('aria-checked')).toBe('true');
    expect(byId('remote-auto-sheet').textContent).toContain('Ask');
    expect(byId('remote-auto-sheet').textContent).not.toContain(i18n.t('remote.auto.notNegotiated'));
    expect(byId('remote-auto-sheet').querySelectorAll('[role="switch"]')).toHaveLength(1);
    expect(disabled('remote-auto-save')).toBe(true);
    const projects = await options('remote-auto-project');
    expect(projects.map(row => row.textContent)).toEqual(['Billing', 'Shipping']);
    await click(projects[1]);
    expect(byId('remote-auto-enabled').getAttribute('aria-checked')).toBe('false');
    expect(absent('remote-auto-branch')).toBe(true);
    expect(disabled('remote-auto-save')).toBe(true);
    expect(reads.changeGitBranch).not.toHaveBeenCalled();
  });

  it('warns about missing server capabilities without blocking local saves', async () => {
    reads.getRemoteTaskBoard.mockResolvedValue({ ...page, autoNegotiated: false });
    reads.saveMulticaAutoExecuteProject.mockResolvedValue(settings);
    await renderPage();
    await click(byId('remote-auto-settings'));
    expect(byId('remote-auto-sheet').textContent).toContain(i18n.t('remote.auto.notNegotiated'));
    await select('remote-auto-project', 'Billing');
    await select('remote-auto-branch', 'release');
    await click(byId('remote-auto-save'));
    expect(reads.saveMulticaAutoExecuteProject).toHaveBeenCalledExactlyOnceWith({ ...entry, baseBranch: 'release' });
  });

  it('bounds the local workspace menu to its trigger so long paths wrap inside the sheet', async () => {
    const workspacePath = 'E:\\projects\\' + 'long-workspace-directory\\'.repeat(6) + 'Gold-Band';
    reads.getMulticaAutoExecuteSettings.mockResolvedValue({ concurrency: 2, projects: [] });
    reads.getConversationWorkspaces.mockResolvedValue([{ projectId: 'local', name: 'Gold-Band', workspacePath }]);
    await renderPage();
    await click(byId('remote-auto-settings'));
    await select('remote-auto-project', 'Billing');
    const [option] = await options('remote-auto-local');
    expect(option.textContent).toContain(workspacePath);
    const menu = option.closest('[role="listbox"]');
    expect(byId('remote-auto-sheet').contains(menu)).toBe(true);
    expect(menu?.classList).toContain('w-[var(--radix-select-trigger-width)]');
    await click(option);
    expect(byId('remote-auto-local').textContent).toBe('Gold-Band');
    expect(reads.getGitBranchPickerSnapshot).toHaveBeenCalledExactlyOnceWith('local', workspacePath);
  });

  it('keeps long baseline branches inside the sheet without changing the selected branch name', async () => {
    const name = 'feature/' + 'long-branch-name-'.repeat(8);
    reads.getGitBranchPickerSnapshot.mockResolvedValue({ ...snapshot, branches: [{ ...snapshot.branches[0], name }] });
    await renderPage();
    await click(byId('remote-auto-settings'));
    await select('remote-auto-project', 'Billing');
    const [option] = await options('remote-auto-branch');
    expect(option.textContent).toBe(name);
    expect(option.closest('[role="listbox"]')?.classList).toContain('w-[var(--radix-select-trigger-width)]');
    await click(option);
    expect(byId('remote-auto-branch').textContent).toBe(name);
    expect(reads.changeGitBranch).not.toHaveBeenCalled();
  });

  it('saves a non-current baseline without checkout or expanding permissions, and retries a rejected save once', async () => {
    const request = deferred<MulticaAutoExecuteSettingsVm>();
    reads.saveMulticaAutoExecuteProject.mockReturnValueOnce(request.promise).mockResolvedValueOnce(settings);
    const { onExecuteTask, onSelectRun } = await renderPage();
    await click(byId('remote-auto-settings'));
    await select('remote-auto-project', 'Billing');
    await select('remote-auto-branch', 'release');
    const save = byId('remote-auto-save');
    await act(async () => { save.click(); save.click(); });
    expect(reads.saveMulticaAutoExecuteProject).toHaveBeenCalledExactlyOnceWith({ ...entry, baseBranch: 'release' });
    expect(disabled('remote-auto-save')).toBe(true);
    expect(disabled('remote-auto-concurrency')).toBe(true);
    await act(async () => request.reject({ code: 'multica.invalid-auto-setting' }));
    expect(byId('remote-auto-sheet').textContent).toContain(i18n.t('remote.auto.invalid'));
    expect(disabled('remote-auto-save')).toBe(false);
    await click(save);
    expect(reads.saveMulticaAutoExecuteProject).toHaveBeenCalledTimes(2);
    expect(absent('remote-auto-sheet')).toBe(true);
    expect(reads.changeGitBranch).not.toHaveBeenCalled();
    expect(reads.startRemoteQueuedTask).not.toHaveBeenCalled();
    expect(onExecuteTask).not.toHaveBeenCalled();
    expect(onSelectRun).not.toHaveBeenCalled();
  });

  it('applies the returned machine limit independently and keeps the current project draft', async () => {
    reads.saveMulticaAutoExecuteConcurrency.mockResolvedValue({ ...settings, concurrency: 3 });
    await renderPage();
    await click(byId('remote-auto-settings'));
    await select('remote-auto-project', 'Billing');
    await click(byId('remote-auto-enabled'));
    const limits = await options('remote-auto-concurrency');
    expect(limits.map(option => option.textContent)).toEqual(['1', '2', '3', '4']);
    await click(limits[3]);
    expect(reads.saveMulticaAutoExecuteConcurrency).toHaveBeenCalledExactlyOnceWith(4);
    expect(byId('remote-auto-concurrency').textContent).toBe('3');
    expect(byId('remote-auto-enabled').getAttribute('aria-checked')).toBe('false');
    expect(reads.saveMulticaAutoExecuteProject).not.toHaveBeenCalled();
  });

  it('rejects unavailable permissions but still allows turning off an existing project', async () => {
    reads.getMulticaAutoExecuteSettings.mockResolvedValue({ concurrency: 2, projects: [
      { ...entry, direct: { ...entry.direct, permissionMode: 'retired' } },
    ] });
    reads.saveMulticaAutoExecuteProject.mockResolvedValue(settings);
    await renderPage();
    await click(byId('remote-auto-settings'));
    await select('remote-auto-project', 'Billing');
    await select('remote-auto-branch', 'release');
    expect(disabled('remote-auto-save')).toBe(true);
    await click(byId('remote-auto-enabled'));
    await click(byId('remote-auto-save'));
    expect(reads.saveMulticaAutoExecuteProject).toHaveBeenCalledExactlyOnceWith({
      ...entry, enabled: false, direct: { ...entry.direct, permissionMode: 'retired' },
    });
  });
});
