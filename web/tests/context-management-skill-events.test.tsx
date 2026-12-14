/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import * as api from '@/api';
import i18n from '@/i18n';
import { ContextManagementPage } from '@/pages/ContextManagementPage';
import { TooltipProvider } from '@/components/ui/tooltip';
import type { SkillMetaVm } from '@/types';

vi.mock('@/api', () => ({
  getProfiles: vi.fn(), getConversationWorkspaces: vi.fn(), listSkills: vi.fn(), listGlobalSkills: vi.fn(), listProjectSkills: vi.fn(), deleteSkill: vi.fn(),
  subscribeRuntimeAssetInstalled: vi.fn(), subscribeRuntimeAssetUninstalled: vi.fn(),
}));
vi.mock('@/components/prompt-kit/markdown', () => ({ Markdown: () => null }));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement;
let root: Root;
const empty: SkillMetaVm[] = [];
const installed: SkillMetaVm[] = [{ assetId: 'daemon-id', name: 'daemon-skill', description: '', source: 'global',
  directoryPath: '/skills/daemon-skill', agentSource: '', syncedAgentTypes: [], loadWarnings: [] }];

beforeEach(async () => {
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.mocked(api.getProfiles).mockResolvedValue({ profiles: [] });
  vi.mocked(api.getConversationWorkspaces).mockResolvedValue([]);
  vi.mocked(api.listGlobalSkills).mockResolvedValue(empty);
  vi.mocked(api.subscribeRuntimeAssetInstalled).mockResolvedValue(() => {});
  vi.mocked(api.subscribeRuntimeAssetUninstalled).mockResolvedValue(() => {});
  await i18n.changeLanguage('en');
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
});
afterEach(async () => {
  expect(api.listSkills).not.toHaveBeenCalled();
  await act(async () => root.unmount());
  document.body.replaceChildren(); vi.resetAllMocks(); vi.unstubAllGlobals();
});
async function mount(initialTab: 'skills' | 'profiles') {
  await act(async () => root.render(<TooltipProvider><ContextManagementPage initialTab={initialTab}
    agentRegistry={null} onAgentRegistryChange={() => {}} /></TooltipProvider>));
}
function emitInstalled(assetType: string) {
  vi.mocked(api.subscribeRuntimeAssetInstalled).mock.lastCall?.[0]({ assetType, installedDisplayName: 'daemon-skill' });
}
function emitUninstalled() {
  vi.mocked(api.subscribeRuntimeAssetUninstalled).mock.lastCall?.[0]({ assetType: 'skill', uninstalledKey: 'daemon-skill' });
}
async function switchTab(label: string) {
  const tab = [...host.querySelectorAll<HTMLElement>('[role="tab"]')].find(el => el.textContent === label)!;
  await act(async () => tab.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })));
}

it('merges install/uninstall bursts with the initial read; a local update leaves the open draft alone', async () => {
  let finish!: (result: SkillMetaVm[]) => void;
  vi.mocked(api.listGlobalSkills).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; })).mockResolvedValueOnce(installed);
  await mount('skills');
  await act(async () => { emitInstalled('skill'); emitUninstalled(); });
  expect(api.listGlobalSkills).toHaveBeenCalledTimes(1);
  await act(async () => finish(empty));
  expect(api.listGlobalSkills).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain('daemon-skill');
  const create = [...host.querySelectorAll('button')].find(el => el.textContent === i18n.t('contextManagement.skills.createSkill'))!;
  await act(async () => create.click());
  const draft = document.querySelector<HTMLInputElement>('[role="dialog"] input')!;
  expect(draft).not.toBeNull();
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(draft, 'unfinished');
    draft.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => emitUninstalled());
  expect(host.textContent).not.toContain('daemon-skill');
  expect(document.querySelector('[role="dialog"] input')).toBe(draft);
  expect(draft.value).toBe('unfinished');
  expect(api.listProjectSkills).not.toHaveBeenCalled();
});

it('never restores a locally deleted Skill from an older daemon-triggered read', async () => {
  let finish!: (result: SkillMetaVm[]) => void;
  vi.mocked(api.listGlobalSkills).mockResolvedValueOnce(installed).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  vi.mocked(api.deleteSkill).mockResolvedValue({ global: empty, project: [] });
  await mount('skills');
  await act(async () => emitInstalled('skill'));
  await act(async () => host.querySelector('svg.lucide-trash-2')!.closest('button')!.click());
  const confirm = [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')]
    .find(el => el.textContent === i18n.t('contextManagement.skills.deleteSkill'))!;
  await act(async () => confirm.click());
  expect(api.deleteSkill).toHaveBeenCalledTimes(1);
  expect(host.textContent).not.toContain('daemon-skill');
  await act(async () => finish(installed));
  expect(host.textContent).not.toContain('daemon-skill');
});

it('reopens during an old read without losing a change received while hidden', async () => {
  let finish!: (result: SkillMetaVm[]) => void;
  vi.mocked(api.listGlobalSkills).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; })).mockResolvedValueOnce(installed);
  await mount('skills');
  await switchTab(i18n.t('contextManagement.skills.projectTab'));
  await act(async () => emitInstalled('skill'));
  await switchTab(i18n.t('contextManagement.skills.globalTab'));
  expect(api.listGlobalSkills).toHaveBeenCalledTimes(1);
  await act(async () => finish(empty));
  expect(host.textContent).toContain('daemon-skill');
});

it('does not scan hidden or unrelated scopes; reopening the global list sees deferred changes', async () => {
  await mount('profiles');
  await act(async () => emitInstalled('skill'));
  expect(api.listGlobalSkills).not.toHaveBeenCalled();
  await switchTab(i18n.t('contextManagement.tabs.skills'));
  expect(api.listGlobalSkills).toHaveBeenCalledTimes(1);
  await act(async () => emitInstalled('workflow'));
  await switchTab(i18n.t('contextManagement.skills.projectTab'));
  await act(async () => emitInstalled('skill'));
  expect(api.listGlobalSkills).toHaveBeenCalledTimes(1);
  expect(api.listProjectSkills).not.toHaveBeenCalled();
  vi.mocked(api.listGlobalSkills).mockResolvedValue(installed);
  await switchTab(i18n.t('contextManagement.skills.globalTab'));
  expect(host.textContent).toContain('daemon-skill');
});
