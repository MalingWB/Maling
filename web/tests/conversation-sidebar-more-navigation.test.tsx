/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

const labels: Record<string, string> = {
  'workspace.browser.title': 'Browser',
  'conversation.sidebar.more': '更多',
  'conversation.sidebar.remoteTaskManagement': '需求管理',
  'scheduled.management.title': '定时任务',
};

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => labels[key] ?? key }),
}));

vi.mock('@/api', async () => {
  const actual = await vi.importActual<typeof import('@/api')>('@/api');
  return { ...actual, saveConversationPreference: vi.fn().mockResolvedValue(undefined) };
});

vi.mock('@/components/ui/scroll-area', () => ({
  ScrollArea: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

import { ConversationSidebar } from '@/components/conversation/ConversationSidebar';
import { browserWebviewHost } from '@/components/workspace/browser/browser-webview-host';
import type { ConversationPage, ConversationSidebarVm } from '@/types';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const sidebarVm: ConversationSidebarVm = {
  loadStatus: 'ready',
  workspaces: [],
  pinRefs: [],
  pinnedTasks: [],
  pinnedTaskPage: { status: 'ready', nextCursor: null },
  recentTasks: [],
  recentTaskPage: { status: 'not-loaded', nextCursor: null },
  tasksByWorkspace: {},
  workspaceTaskPages: {},
  lastActiveWorkspaceId: null,
};

const callbacks = {
  onNewConversation: () => {},
  onSearch: () => {},
  onPinTask: () => {},
  onUnpinTask: () => {},
  onRenameTask: () => {},
  onDeleteTask: () => {},
  onRetryBootstrap: () => {},
  onRequestWorkspaceTasks: () => {},
  onRequestPinnedTasks: () => {},
  onRequestRecentTasks: () => {},
  onRequestTaskRuns: () => {},
};

function findButton(container: HTMLElement, label: string) {
  return [...container.querySelectorAll<HTMLButtonElement>('button')]
    .find((button) => button.textContent?.trim() === label);
}

function openMore(button: HTMLElement) {
  return act(async () => button.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })));
}
function item(label: string) {
  return [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(el => el.textContent === label);
}

afterEach(() => {
  document.body.replaceChildren();
});

describe('ConversationSidebar more navigation', () => {
  it('blocks the native browser only while the open menu overlaps its viewport', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    host.setAttribute('data-browser-native-host', '');
    host.getBoundingClientRect = () => new DOMRect(200, 0, 600, 500);
    const root = createRoot(document.body.appendChild(document.createElement('div')));
    try {
      await act(async () => root.render(<ConversationSidebar {...callbacks} vm={sidebarVm} active={{ kind: 'conversation-home' }} onSelect={vi.fn()} />));
      await openMore(findButton(document.body, '更多')!);
      const menu = document.querySelector<HTMLElement>('[data-conversation-sidebar-more-content]')!;
      menu.getBoundingClientRect = () => new DOMRect(10, 10, 150, 150);
      expect(browserWebviewHost.hasBlockingOverlay()).toBe(false);
      menu.getBoundingClientRect = () => new DOMRect(190, 10, 150, 150);
      expect(browserWebviewHost.hasBlockingOverlay()).toBe(true);
    } finally { await act(async () => root.unmount()); }
    expect(browserWebviewHost.hasBlockingOverlay()).toBe(false);
  });
  it('opens on mouse hover without stealing focus, stays open over its items and closes on leave', async () => {
    const container = document.body.appendChild(document.createElement('div'));
    const input = document.body.appendChild(document.createElement('textarea'));
    const root = createRoot(container);
    const mouse = (el: Element, type: string, relatedTarget: Element | null = null) => {
      el.dispatchEvent(Object.assign(new MouseEvent(type, { bubbles: true, relatedTarget }), { pointerType: 'mouse' }));
    };
    try {
      await act(async () => root.render(<ConversationSidebar {...callbacks} vm={sidebarVm} active={{ kind: 'conversation-home' }} onSelect={vi.fn()} />));
      const trigger = findButton(container, '更多')!;
      input.focus();
      await act(async () => mouse(trigger, 'pointermove'));
      await vi.waitFor(() => expect(trigger.getAttribute('aria-expanded')).toBe('true'));
      expect(document.activeElement).toBe(input);
      const menu = document.querySelector('[data-conversation-sidebar-more-content]')!;
      await act(async () => {
        mouse(trigger, 'pointerout', menu);
        mouse(menu, 'pointerover', trigger);
        await new Promise(resolve => setTimeout(resolve, 250));
      });
      expect(trigger.getAttribute('aria-expanded')).toBe('true');
      await act(async () => mouse(menu, 'pointerout', document.body));
      await vi.waitFor(() => expect(trigger.getAttribute('aria-expanded')).toBe('false'));
      expect(document.activeElement).toBe(input);
    } finally { await act(async () => root.unmount()); }
  });

  it.each(['outside click', 'Escape'] as const)('leaves focus at the intended target after %s', async dismissal => {
    const container = document.body.appendChild(document.createElement('div'));
    const outside = document.body.appendChild(document.createElement('textarea'));
    const root = createRoot(container);
    try {
      await act(async () => root.render(<ConversationSidebar {...callbacks} vm={sidebarVm} active={{ kind: 'conversation-home' }} onSelect={vi.fn()} />));
      const trigger = findButton(container, '更多')!;
      await openMore(trigger);
      expect(trigger.getAttribute('aria-expanded')).toBe('true');
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
      await act(async () => {
        if (dismissal === 'Escape') {
          document.activeElement?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        } else {
          outside.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }));
          outside.focus();
          outside.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, button: 0 }));
          outside.click();
        }
      });
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
      expect(trigger.getAttribute('aria-expanded')).toBe('false');
      expect(document.activeElement).toBe(dismissal === 'Escape' ? trigger : outside);
    } finally { await act(async () => root.unmount()); }
  });

  it('keeps low-frequency management pages collapsed until the user expands them', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const onSelect = vi.fn();

    try {
      await act(async () => {
        root.render(
          <ConversationSidebar
            {...callbacks}
            vm={sidebarVm}
            active={{ kind: 'conversation-home' }}
            onSelect={onSelect}
          />,
        );
      });

      const moreButton = findButton(container, '更多');
      expect(moreButton).toBeDefined();
      expect(moreButton?.getAttribute('aria-expanded')).toBe('false');
      expect(findButton(container, '需求管理')).toBeUndefined();
      expect(findButton(container, '定时任务')).toBeUndefined();

      await openMore(moreButton!);

      expect(moreButton?.getAttribute('aria-expanded')).toBe('true');
      const moreContent = document.querySelector<HTMLElement>('[data-conversation-sidebar-more-content]');
      expect(moreContent).not.toBeNull();
      expect(moreContent?.className).not.toMatch(/\bpl-/u);
      expect(container.contains(moreContent)).toBe(false);
      expect(item('forge.history.title')).toBeDefined();
      expect(item('需求管理')).toBeDefined();
      expect(item('定时任务')).toBeDefined();

      await act(async () => item('Browser')?.click());
      expect(onSelect).toHaveBeenCalledWith({ kind: 'browser' });
      await openMore(moreButton!);
      await act(async () => item('需求管理')?.click());
      expect(onSelect).toHaveBeenCalledWith({ kind: 'remote-tasks' });
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('marks More current without opening a menu on route navigation', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const render = async (active: ConversationPage) => {
      await act(async () => {
        root.render(
          <ConversationSidebar
            {...callbacks}
            vm={sidebarVm}
            active={active}
            onSelect={() => {}}
          />,
        );
      });
    };

    try {
      await render({ kind: 'conversation-home' });
      expect(findButton(container, '更多')?.getAttribute('aria-expanded')).toBe('false');

      await render({ kind: 'remote-tasks' });
      expect(findButton(container, '更多')?.getAttribute('aria-expanded')).toBe('false');
      expect(findButton(container, '更多')?.getAttribute('aria-current')).toBe('page');

      await render({ kind: 'scheduled-task-detail', projectId: 'project-a', scheduledTaskId: 'schedule-a' });
      expect(findButton(container, '更多')?.getAttribute('aria-expanded')).toBe('false');
      expect(findButton(container, '更多')?.getAttribute('aria-current')).toBe('page');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('hides requirement management from the default-channel navigation projection', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <ConversationSidebar
            {...callbacks}
            vm={sidebarVm}
            active={{ kind: 'remote-tasks' }}
            showRemoteTaskManagement={false}
            onSelect={() => {}}
          />,
        );
      });

      const moreButton = findButton(container, '更多');
      expect(moreButton?.getAttribute('aria-expanded')).toBe('false');
      await openMore(moreButton!);

      expect(item('需求管理')).toBeUndefined();
      expect(item('定时任务')).toBeDefined();
    } finally {
      await act(async () => root.unmount());
    }
  });
});
