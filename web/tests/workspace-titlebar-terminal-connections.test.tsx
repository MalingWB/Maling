/** @vitest-environment jsdom */
// Fix 16 (PR-46 review): on the connections management page
// (`connections-terminal`), the title bar terminal button rendered but never
// responded. Root cause: that page has no workspace scope
// (`rightWorkspaceScope === null` → `workspace.scopeKey === null`), so
// `openTerminalResource` bailed out at its `if (!scopeKey) return` guard and
// the button's callback silently did nothing. The shell now provisions a draft
// scope for that page, and the terminal button must open the terminal dock tab.
import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const titleBarProbe = vi.hoisted(() => ({ onOpenTerminal: null as null | (() => void) }));

vi.mock('@/api', async () => {
  const actual = await vi.importActual<typeof import('@/api')>('@/api');
  return { ...actual, saveConversationPreference: vi.fn().mockResolvedValue(undefined) };
});

// Capture the onOpenTerminal callback the shell passes to the title bar.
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
}));
vi.mock('@/components/ui/sheet', () => ({
  Sheet: () => null,
  SheetContent: ({ children }: { children?: React.ReactNode }) => <div>{children}</div>,
  SheetTitle: ({ children }: { children?: React.ReactNode }) => <div>{children}</div>,
}));

import { WorkspaceShell } from '@/components/workspace/WorkspaceShell';
import { FALLBACK_WORKSPACE_LAYOUT } from '@/components/workspace/workspace-layout';
import { ConversationWorkspaceStore } from '@/components/workspace/right-workspace-context';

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
  onNewConversation: () => {},
  onSearch: () => {},
  onPinTask: () => {},
  onUnpinTask: () => {},
  onRenameTask: () => {},
  onDeleteTask: () => {},
};

describe('WorkspaceShell title bar terminal button (fix 16)', () => {
  it('opens the terminal dock tab when clicked on the connections management page', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root: Root = createRoot(container);
    try {
      await act(async () => {
        root.render(
          <WorkspaceShell
            {...commonProps}
            active={{ kind: 'connections-terminal' }}
            vm={{ workspaces: [], pinnedTasks: [], tasksByWorkspace: {}, preferences: null }}
          >
            <div />
          </WorkspaceShell>,
        );
      });

      // The shell passes a callback (not undefined) for the title bar button.
      expect(titleBarProbe.onOpenTerminal).toBeTypeOf('function');
      // Clicking it opens the terminal resource in the right dock.
      await act(async () => { titleBarProbe.onOpenTerminal?.(); });
      await act(async () => { await Promise.resolve(); });
      expect(container.querySelector('[data-testid="right-workspace-dock"]')).not.toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });
});
