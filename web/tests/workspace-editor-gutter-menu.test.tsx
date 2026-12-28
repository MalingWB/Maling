/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { EditorView } from '@codemirror/view';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { WorkspaceFileEditor } from '@/components/workspace/files/WorkspaceFileEditor';
import { TooltipProvider } from '@/components/ui/tooltip';
import '@/i18n';

vi.mock('@/api', () => ({
  listExternalApps: async () => [],
  getExternalAppPreferences: async () => ({ hidden: [], order: [], custom: [] }),
  openWithExternalApp: vi.fn(),
  openFileWithSystemApp: vi.fn(),
}));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const originalClientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientHeight');

beforeEach(() => {
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, get: () => 480 });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 800, 480));
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: function* iterator() { return; } });
  Range.prototype.getBoundingClientRect = () => new DOMRect(0, 0, 1, 18);
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: vi.fn().mockResolvedValue(undefined) } });
});

afterEach(() => {
  document.body.replaceChildren();
  vi.restoreAllMocks();
  if (originalClientHeight) Object.defineProperty(HTMLElement.prototype, 'clientHeight', originalClientHeight);
});

const props = {
  documentKey: 'gutter-menu',
  value: 'const a = 1;\nconst b = 2;\nconst c = 3;\n',
  editable: false,
  language: 'javascript',
  highlight: false,
  contentRevision: 1,
  target: null,
  targetRevision: 0,
  onChange: () => undefined,
  onSave: () => undefined,
  initialStateJson: null,
  onPersistState: () => undefined,
};

describe('editor line-number gutter menu', () => {
  it('opens only from the gutter and copies the path with the line under the pointer', async () => {
    vi.spyOn(EditorView.prototype, 'posAtCoords').mockImplementation(function (this: EditorView) {
      return this.state.doc.line(2).from;
    });
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    const onCopyFailed = vi.fn();
    const onError = vi.fn();
    try {
      await act(async () => root.render(
        <TooltipProvider>
          <WorkspaceFileEditor
            {...props}
            lineActions={{
              absolutePath: '\\\\?\\D:\\repo\\src\\a.ts',
              relativePath: 'src/a.ts',
              openWith: { projectId: 'p', workspacePath: null, canonicalPath: 'D:/repo/src/a.ts', externalAccessToken: null },
              onError,
              onCopyFailed,
            }}
          />
        </TooltipProvider>,
      ));
      await act(async () => { await vi.waitFor(() => expect(container.querySelector('.cm-editor')).not.toBeNull()); });
      const gutters = container.querySelector<HTMLElement>('.cm-gutters')!;
      expect(gutters).not.toBeNull();
      // A content-area right click never opens the gutter menu.
      const content = container.querySelector<HTMLElement>('.cm-content')!;
      await act(async () => { content.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 200, clientY: 20 })); });
      expect(document.querySelector('[data-gutter-line-menu="true"]')).toBeNull();
      await act(async () => { gutters.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 20 })); });
      await act(async () => { await Promise.resolve(); });
      const items = Array.from(document.querySelectorAll<HTMLElement>('[data-gutter-line-menu="true"] [role="menuitem"]')).map((item) => item.textContent?.trim());
      expect(items).toEqual(['复制带行号的路径', '复制相对路径（带行号）', '用默认应用打开']);
      await act(async () => { document.querySelector<HTMLElement>('[data-gutter-line-menu="true"] [role="menuitem"]')!.click(); });
      // The extended-length prefix is stripped and the gutter line (2) is appended.
      expect(navigator.clipboard.writeText).toHaveBeenLastCalledWith('D:\\repo\\src\\a.ts:2');
      expect(onCopyFailed).not.toHaveBeenCalled();
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('renders no gutter menu without line actions', async () => {
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    try {
      await act(async () => root.render(<TooltipProvider><WorkspaceFileEditor {...props} /></TooltipProvider>));
      await act(async () => { await vi.waitFor(() => expect(container.querySelector('.cm-editor')).not.toBeNull()); });
      await act(async () => { container.querySelector<HTMLElement>('.cm-gutters')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 10, clientY: 20 })); });
      await act(async () => { await Promise.resolve(); });
      expect(document.querySelector('[data-gutter-line-menu="true"]')).toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });
});
