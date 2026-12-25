/** @vitest-environment jsdom */

import React, { act, useEffect } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { TurnFileChangesCard } from '@/components/acp/TurnFileChangesCard';
import { TooltipProvider } from '@/components/ui/tooltip';
import { RightWorkspaceDock } from '@/components/workspace/RightWorkspaceDock';
import { createConversationWorkspaceScope, RightWorkspaceProvider } from '@/components/workspace/right-workspace-context';
import { useWorkspaceFileReferenceBridge } from '@/components/workspace/workspace-file-reference-bridge';
import { clearTurnFileChangeSetCacheForTests } from '@/lib/turn-file-change-set-cache';
import type { AcpUiEventVm, PromptWorkspaceFileRef, RightWorkspaceFileTargetVm, TurnFileChangeSetVm } from '@/types';

const mocks = vi.hoisted(() => ({ changeSet: vi.fn(), resolve: vi.fn(), reveal: vi.fn(), reference: vi.fn() }));
vi.mock('@/api', () => ({
  getTurnFileChangeSet: mocks.changeSet,
  resolveRightWorkspaceFileTarget: mocks.resolve,
  revealRightWorkspaceFile: mocks.reveal,
  // No editor detected in tests: the "打开方式" row degrades to "用默认应用打开".
  listExternalApps: async () => [],
  getExternalAppPreferences: async () => ({ hidden: [], order: [], custom: [] }),
  openWithExternalApp: vi.fn(),
  openFileWithSystemApp: vi.fn(),
}));
vi.mock('@/components/workspace/AgentConversationPanel', () => ({ AgentConversationPanel: () => null }));

const scope = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
const source: Extract<PromptWorkspaceFileRef, { kind: 'turn-attachment' }> = {
  kind: 'turn-attachment',
  locator: { projectId: 'project-1', taskId: 'task-1', runId: 'run-1', roundId: 'round-1', nodeId: 'node-1', attemptId: 'attempt-1', branchId: 'root' },
  changeSetId: 'set-1',
  attachmentId: 'attachment-1',
};
const manifest: TurnFileChangeSetVm = {
  id: source.changeSetId, turnId: 'turn-1', promptEventId: 'prompt-1', branchId: 'root', status: 'finalized',
  startedAt: '2026-10-28T00:00:00Z', changes: [], limitationCodes: [],
  summary: { fileCount: 0, addedFiles: 0, modifiedFiles: 0, deletedFiles: 0, addedLines: 0, deletedLines: 0 },
  attachments: [{ id: source.attachmentId, name: 'report.md', relativePath: 'reports/report.md', byteLength: 128 }],
};
const event: AcpUiEventVm = { id: 'event-1', seq: 1, timestamp: manifest.startedAt, kind: 'fileChangeSet',
  status: 'finalized', raw: { changeSetId: source.changeSetId, attachmentCount: 1, summary: manifest.summary } };
const target: RightWorkspaceFileTargetVm = { source, projectId: 'project-1', name: 'report.md',
  absolutePath: 'D:/runtime/attempt/attachments/reports/report.md', relativePath: 'reports/report.md',
  relativeBase: 'attachment', workspacePath: null, byteLength: 128, mimeType: 'text/markdown', availability: { kind: 'available' } };

function ComposerTarget() {
  const bridge = useWorkspaceFileReferenceBridge();
  useEffect(() => bridge.register({ addWorkspaceFileRef: mocks.reference, addQuote: () => ({ kind: 'added' }) }), [bridge]);
  return null;
}

let root: Root;
let container: HTMLDivElement;
beforeEach(() => {
  vi.clearAllMocks();
  clearTurnFileChangeSetCacheForTests();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} unobserve() {} });
  mocks.changeSet.mockResolvedValue(manifest);
  mocks.resolve.mockResolvedValue(target);
  mocks.reveal.mockResolvedValue(undefined);
  mocks.reference.mockReturnValue({ kind: 'added' });
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: vi.fn().mockResolvedValue(undefined) } });
  container = document.body.appendChild(document.createElement('div'));
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  clearTurnFileChangeSetCacheForTests();
  vi.unstubAllGlobals();
});

it('opens a delivery card attachment in the real dock and executes all four menu actions against its manifest identity', async () => {
  await act(async () => root.render(
    <TooltipProvider><RightWorkspaceProvider scope={scope} workLocation={{ kind: 'main' }}>
      <ComposerTarget />
      <TurnFileChangesCard event={event} locator={source.locator} />
      <RightWorkspaceDock />
    </RightWorkspaceProvider></TooltipProvider>,
  ));
  await act(async () => container.querySelector<HTMLButtonElement>('[data-turn-attachments-card] [role="listitem"]')!.click());
  // The drawer shows the opened attachment resource; no tab strip exists.
  expect(container.querySelector('[data-right-workspace-empty="true"]')).toBeNull();
  expect(container.querySelector('[data-right-workspace-tab-strip="true"]')).toBeNull();
  expect(mocks.resolve).not.toHaveBeenCalled();
  // The attachment row itself hosts the file reference context menu.
  const openMenu = async () => act(async () => {
    container.querySelector<HTMLElement>('[data-turn-attachments-card] [role="listitem"]')!
      .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2, clientX: 10, clientY: 10 }));
  });
  const labels = () => [...document.querySelectorAll('[role="menuitem"]')].map(item => item.textContent?.trim() ?? '');
  const select = async (label: string) => act(async () => {
    const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((candidate) => candidate.textContent?.trim().startsWith(label));
    expect(item, `menu item ${label}`).toBeInstanceOf(HTMLElement);
    item!.click();
  });

  await openMenu();
  // Unified menu v1: ① 打开方式 · 在文件管理器中打开 ── ② 引用到对话 · 复制路径 · 复制相对路径 ── 固定 ── 关闭族.
  expect(labels().slice(0, 5)).toEqual(['用默认应用打开', '在文件管理器中打开', '引用到对话', '复制绝对路径', '复制相对路径']);
  // The chat attachment row has no tab, so it offers no pin or close family.
  expect(labels()).toHaveLength(5);
  expect(mocks.resolve).toHaveBeenCalledExactlyOnceWith(source);
  await select('复制绝对路径');
  expect(navigator.clipboard.writeText).toHaveBeenLastCalledWith(target.absolutePath);
  await openMenu();
  await select('复制相对路径');
  expect(navigator.clipboard.writeText).toHaveBeenLastCalledWith('reports/report.md');
  await openMenu();
  await select('在文件管理器中打开');
  expect(mocks.reveal).toHaveBeenCalledExactlyOnceWith(source);
  await openMenu();
  await select('引用到对话');
  expect(mocks.reference).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ source, name: 'report.md', canonicalPath: target.absolutePath }), { isDocked: false });
});
