/** @vitest-environment jsdom */
// Fix 16 (PR-46 review): on the connections management page
// (`connections-terminal`), the workspace has no scope
// (`rightWorkspaceScope === null` → `workspace.scopeKey === null`), so
// `openTerminalResource` bailed out at its `if (!scopeKey) return` guard and
// the entry silently did nothing. The shell now provisions a draft scope for
// that page.
//
// The title bar terminal button was removed (connections entry moved beside
// the composer draft box; the terminal opens from the workspace icon rail).
// The shell must still expose the open-terminal callback for the global
// Cmd/Ctrl+T shortcut, and it must open the terminal dock tab.
import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const titleBarProbe = vi.hoisted(() => ({ onOpenTerminal: null as null | (() => void) }));

vi.mock('@/api', async () => {
  const actual = await vi.importActual<typeof import('@/api')>('@/api');
  return { ...actual, saveConversationPreference: vi.fn().mockResolvedValue(undefined) };
});

// Capture the onOpenTerminal callback the shell passes to the title bar; the
// shell still owns the Cmd/Ctrl+T wiring that opens the terminal resource.
vi.mock('@/components/AppTitleBar', () => ({
  AppTitleBar: (props: { onOpenTerminal?: () => void }) => {
    titleBarProbe.onOpenTerminal = props.onOpenTerminal ?? null;
    return <header data-testid="app-title-bar" />;
  },
}));

vi.mock('@/components/conversation/ConversationSidebar', () => ({
  ConversationSidebar: () => <aside data-testid="conversation-sidebar" />,
}));
vi.mock('@/components/conversation/ProjectMemorySheet', () => ({
  ProjectMemorySheet: () => null,
}));
vi.mock('@/components/workspace/RightWorkspaceDock', () => ({
  RightWorkspaceDock: () => <aside data-testid="right-workspace-dock" />,
  RightWorkspaceIconRail: () => <aside data-testid="right-workspace-icon-rail" />,
  RIGHT_WORKSPACE_ICON_RAIL_WIDTH: 48,
}));
vi.mock('@/components/ui/sheet', () => ({
  Sheet: () => null,
  SheetContent: ({ children }: { children?: React.ReactNode }) => <div>{children}</div>,
  SheetTitle: ({ children }: { children?: React.ReactNode }) => <div>{children}</div>,
}));

import { WorkspaceShell } from '@/components/workspace/WorkspaceShell';
import { FALLBACK_WORKSPACE_LAYOUT } from '@/components/workspace/workspace-layout';
import { ConversationWorkspaceStore, useRightWorkspace } from '@/components/workspace/right-workspace-context';
let workspace: ReturnType<typeof useRightWorkspace>;
function Probe() { workspace = useRightWorkspace(); return null; }


declare global {
  // eslint-disable-next-line no-var
  var IS_REACT_ACT_ENVIRONMENT: boolean;
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const browserPreferences = {
  schemaVersion: 1 as const,
  searchEngine: 'baidu' as const,
  openLocalLinksInBrowser: true,
  openWebLinksInBrowser: true,
};

beforeEach(() => {
  titleBarProbe.onOpenTerminal = null;
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.replaceChildren();
});

const commonProps = {
  appName: 'Gold Band',
  windowFrameStyle: 'native-compositor' as const,
  browserPreferences,
  appConfig: {
    acpSessionTitleRefreshEnabled: false,
    acpChatEventPageSize: 360,
    acpChatEventWindowPageCount: 3,
    acpChatResourceCacheSessionCount: 8,
    turnFiles: { cardPreviewLimit: 3, attachmentCardPreviewLimit: 1 },
    workspaceLayout: FALLBACK_WORKSPACE_LAYOUT,
  },
  conversationWorkspaceStore: new ConversationWorkspaceStore(),
  sidebarCollapsed: false,
  onSelect: () => {},
  onToggleSidebar: () => {},
  onOpenPersonalAnalytics: () => {},
  onNewConversation: () => {},
  onNewConversationInWorkspace: () => {},
  onRetryBootstrap: () => {},
  onRequestWorkspaceTasks: () => {},
  onRequestPinnedTasks: () => {},
  onRequestRecentTasks: () => {},
  onRequestTaskRuns: () => {},
  onSearch: () => {},
  onPinTask: () => {},
  onUnpinTask: () => {},
  onRenameTask: () => {},
  onDeleteTask: () => {},
};

describe('WorkspaceShell terminal entry on the connections management page', () => {
  it('stops passing a title bar terminal callback (button removed)', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root: Root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <WorkspaceShell
            {...commonProps}
            active={{ kind: 'connections-terminal' }}
            vm={{
      loadStatus: 'ready' as const,
      workspaces: [],
      pinRefs: [],
      pinnedTasks: [],
      pinnedTaskPage: { status: 'ready' as const, nextCursor: null },
      tasksByWorkspace: {},
      workspaceTaskPages: {},
      lastActiveWorkspaceId: null,
      recentTasks: [],
      recentTaskPage: { status: 'ready' as const, nextCursor: null },
      preferences: null,
    }}
          >
            <div />
          </WorkspaceShell>,
        );
      });
      expect(titleBarProbe.onOpenTerminal).toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('still opens the terminal dock tab via the Cmd/Ctrl+T shortcut', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root: Root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <WorkspaceShell
            {...commonProps}
            active={{ kind: 'connections-terminal' }}
            vm={{
      loadStatus: 'ready' as const,
      workspaces: [],
      pinRefs: [],
      pinnedTasks: [],
      pinnedTaskPage: { status: 'ready' as const, nextCursor: null },
      tasksByWorkspace: {},
      workspaceTaskPages: {},
      lastActiveWorkspaceId: null,
      recentTasks: [],
      recentTaskPage: { status: 'ready' as const, nextCursor: null },
      preferences: null,
    }}
          >
            <Probe />
          </WorkspaceShell>,
        );
      });
      // Global shortcut: (metaKey||ctrlKey)+'t' outside a text field.
      await act(async () => {
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 't', metaKey: true, bubbles: true }));
      });
      await act(async () => { await Promise.resolve(); });
      expect(container.querySelector('[data-testid="right-workspace-dock"]')).not.toBeNull();
      const terminal = () => workspace.tabs.find(tab => tab.kind === 'terminal')!;
      await act(async () => workspace.rememberTerminalSelection(terminal(), null, 'ssh'));
      expect(terminal().selection?.sessionId).toBe('ssh');
      await act(async () => workspace.closeWorkspace());
      await act(async () => { window.dispatchEvent(new KeyboardEvent('keydown', { key: 't', ctrlKey: true })); });
      expect(terminal().selection?.sessionId).toBe('ssh');
    } finally {
      await act(async () => root.unmount());
    }
  });
});
