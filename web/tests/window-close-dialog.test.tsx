/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
vi.mock('@/api', () => ({
  completeMainWindowClose: vi.fn(),
  resolveAppExit: vi.fn(),
  subscribeAppExitRequested: vi.fn(),
}));
vi.mock('@/api/shared', () => ({ isTauriRuntime: () => false }));

import { WindowCloseSaveFailureDialog, WorkspaceWindowCloseProgress } from '@/components/WindowCloseCoordinator';
import { loadI18nLanguage } from '@/i18n';

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  await loadI18nLanguage('zh-CN');
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = '';
});

describe('window close save failure dialog', () => {
  it('offers retry, cancel, and discard decisions', async () => {
    const container = document.createElement('div');
    document.body.appendChild(container);
    const root = createRoot(container);
    const onDecision = vi.fn();

    await act(async () => {
      root.render(
        <WindowCloseSaveFailureDialog
          open
          action="exit"
          onOpenChange={() => {}}
          onDecision={onDecision}
        />,
      );
    });

    const buttons = [...document.body.querySelectorAll('button')];
    expect(document.body.textContent).toContain('部分文件无法保存');
    expect(buttons.map((button) => button.textContent)).toEqual([
      '重试保存',
      '取消关闭',
      '放弃修改并退出',
    ]);

    for (const [index, decision] of ['retry', 'cancel', 'discard'].entries()) {
      await act(async () => buttons[index]?.click());
      expect(onDecision).toHaveBeenNthCalledWith(index + 1, decision);
    }

    await act(async () => root.unmount());
  });
});

it('shows the localized file-saving status while closing', async () => {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  try {
    await act(async () => root.render(<WorkspaceWindowCloseProgress />));
    expect(document.querySelector('[role="status"]')?.textContent).toBe('保存中');
  } finally {
    await act(async () => root.unmount());
  }
});
