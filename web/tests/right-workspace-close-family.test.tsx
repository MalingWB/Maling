/** @vitest-environment jsdom */
import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  createDraftConversationWorkspaceScope,
  RightWorkspaceProvider,
  useRightWorkspace,
  useRightWorkspaceCommands,
  type RightWorkspaceCommands,
} from '@/components/workspace/right-workspace-context';
import '@/i18n';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

vi.mock('@/lib/conversation-event-router', async () => {
  const actual = await vi.importActual<typeof import('@/lib/conversation-event-router')>('@/lib/conversation-event-router');
  return { ...actual, useConversationBranchLiveSnapshot: () => ({ revision: 1, contentRevision: 1, status: null, attention: true }) };
});

let commands!: RightWorkspaceCommands;
let state!: ReturnType<typeof useRightWorkspace>;

function Probe() {
  const workspace = useRightWorkspace();
  commands = useRightWorkspaceCommands();
  state = workspace;
  return <output data-tabs={workspace.tabs.map((tab) => `${tab.key}${tab.pinned ? '*' : ''}`).join(',')} />;
}

const tool = (key: string) => ({ kind: 'terminal' as const, key, scopeKey: 'draft:default', title: key, attention: false });
const tabs = (host: HTMLElement) => host.querySelector('output')!.dataset.tabs;

describe('right workspace close family', () => {
  let host: HTMLDivElement;
  let root: ReturnType<typeof createRoot>;

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.clearAllMocks();
  });

  async function mount() {
    host = document.body.appendChild(document.createElement('div'));
    root = createRoot(host);
    await act(async () => root.render(<RightWorkspaceProvider><Probe /></RightWorkspaceProvider>));
  }

  async function openTools(...keys: string[]) {
    for (const key of keys) await act(async () => { await commands.openResource(tool(key)); });
  }

  it('closes every unpinned tab, keeps pinned ones, and respects the per-resource veto', async () => {
    await mount();
    await openTools('t1', 't2', 't3');
    expect(tabs(host)).toBe('t1,t2,t3');
    expect(commands.listTabs().map((tab) => tab.key)).toEqual(['t1', 't2', 't3']);

    await act(async () => commands.setTabPinned('t2', true));
    expect(tabs(host)).toBe('t1,t2*,t3');

    await act(async () => commands.closeTabsToRight('t1'));
    expect(tabs(host)).toBe('t1,t2*');

    await openTools('t4');
    await act(async () => commands.closeOtherTabs('t1'));
    // t2 is pinned: "关闭其他" skips it, closes t4, and keeps the anchor.
    expect(tabs(host)).toBe('t1,t2*');

    await openTools('t5');
    const unregister = state.registerResourceCloseResolver('terminal', () => false);
    try {
      await act(async () => commands.closeAllTabs());
      expect(tabs(host)).toBe('t1,t2*,t5');
    } finally {
      unregister();
    }
    await act(async () => commands.closeAllTabs());
    expect(tabs(host)).toBe('t2*');
    await act(async () => commands.setTabPinned('t2', false));
    await act(async () => commands.closeAllTabs());
    expect(tabs(host)).toBe('');
  });

  it('keeps a pinned terminal on file-tree reopen and close-all only in its own scope', async () => {
    await mount();
    await openTools('terminal', 'other');
    await act(async () => commands.setTabPinned('terminal', true));
    const request = { ...tool('terminal'), initialCwd: 'D:/repo/src' };
    await act(async () => { await commands.openResource(request); });
    expect(commands.getResource('terminal')).toMatchObject({ initialCwd: request.initialCwd });
    await act(async () => commands.closeAllTabs());
    expect(tabs(host)).toBe('terminal*');

    const otherScope = createDraftConversationWorkspaceScope('other');
    await act(async () => root.render(<RightWorkspaceProvider scope={otherScope}><Probe /></RightWorkspaceProvider>));
    await act(async () => { await commands.openResource({ ...request, scopeKey: otherScope.key }); });
    expect(tabs(host)).toBe('terminal');
    await act(async () => commands.closeAllTabs());
    expect(tabs(host)).toBe('');

    await act(async () => root.render(<RightWorkspaceProvider><Probe /></RightWorkspaceProvider>));
    expect(tabs(host)).toBe('terminal*');
    await act(async () => { await commands.openResource({ ...request, pinned: false }); });
    await act(async () => { await commands.openResource(request); });
    await act(async () => commands.closeAllTabs());
    expect(tabs(host)).toBe('');
  });

  it('is a no-op for unknown keys and keeps command identities stable across tab changes', async () => {
    await mount();
    const before = commands;
    await openTools('t1');
    await act(async () => commands.closeOtherTabs('missing'));
    await act(async () => commands.closeTabsToRight('missing'));
    expect(tabs(host)).toBe('t1');
    // Commands are read through refs; the identity contract is pinned separately, assert nothing here broke it.
    expect(before).toBe(commands);
  });
});
