/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { FALLBACK_WORKSPACE_FILES } from '@/components/workspace/workspace-layout';
import { fileContentStore } from '@/components/workspace/files/file-content-store';

vi.mock('@/components/workspace/files/WorkspaceFileEditor', () => ({
  WorkspaceFileEditor: (props: {
    documentKey: string;
    editable: boolean;
    highlight: boolean;
    markdownMode: string | null;
    markdownLivePreviewAvailable: boolean;
    markdownRenderedPreviewAvailable: boolean;
    onMarkdownModeChange?: (mode: 'live-preview' | 'source') => void;
  }) => (
    <div
      data-testid="readonly-markdown-editor"
      data-document-key={props.documentKey}
      data-editable={String(props.editable)}
      data-highlight={String(props.highlight)}
      data-markdown-mode={props.markdownMode}
      data-live-preview-available={String(props.markdownLivePreviewAvailable)}
      data-rendered-preview-available={String(props.markdownRenderedPreviewAvailable)}
    >
      <button type="button" onClick={() => props.onMarkdownModeChange?.('live-preview')}>back to preview</button>
    </div>
  ),
}));

import { ReadonlyMarkdownWorkspaceViewer } from '@/components/workspace/files/ReadonlyMarkdownWorkspaceViewer';
import { MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY } from '@/lib/markdown-view-preference';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

async function clickViewOption(container: HTMLElement, option: 'preview' | 'source') {
  const target = container.querySelector<HTMLButtonElement>(`[data-markdown-view-option="${option}"]`);
  expect(target, `view option ${option}`).toBeInstanceOf(HTMLButtonElement);
  // Radix tabs activate on mousedown (left button), not on click.
  await act(async () => target?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })));
}

describe('read-only Markdown workspace viewer', () => {
  beforeEach(() => {
    localStorage.clear();
    fileContentStore.configure({
      ...FALLBACK_WORKSPACE_FILES,
      textHighlightMaxChars: 20,
      markdownLivePreviewMaxChars: 40,
    });
  });

  afterEach(() => {
    fileContentStore.configure(FALLBACK_WORKSPACE_FILES);
    document.body.replaceChildren();
    localStorage.clear();
  });

  it('opens in the rendered preview, switches to source per document and remembers the choice by extension', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <ReadonlyMarkdownWorkspaceViewer documentKey="run:a.md" value="# A" documentPath="D:/repo/docs/a.md" />
          </TooltipProvider>,
        );
      });
      expect(container.querySelector('[data-markdown-rendered-view="true"]')).not.toBeNull();
      expect(container.querySelector('[data-testid="readonly-markdown-editor"]')).toBeNull();
      expect(container.querySelector('[data-markdown-view-option="preview"]')?.getAttribute('data-state')).toBe('active');

      await clickViewOption(container, 'source');
      const editor = container.querySelector<HTMLElement>('[data-testid="readonly-markdown-editor"]');
      expect(editor?.dataset.markdownMode).toBe('source');
      expect(editor?.dataset.editable).toBe('false');
      expect(editor?.dataset.renderedPreviewAvailable).toBe('true');
      expect(JSON.parse(localStorage.getItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY) ?? '{}')).toEqual({
        schemaVersion: 1,
        byExtension: { md: 'source' },
      });

      // A different document of the same extension follows the remembered preference.
      await act(async () => {
        root.render(
          <TooltipProvider>
            <ReadonlyMarkdownWorkspaceViewer documentKey="run:b.md" value="# B" documentPath="D:/repo/docs/b.md" />
          </TooltipProvider>,
        );
      });
      expect(container.querySelector<HTMLElement>('[data-testid="readonly-markdown-editor"]')?.dataset.documentKey).toBe('run:b.md');
      expect(container.querySelector('[data-markdown-rendered-view="true"]')).toBeNull();

      // Another extension is untouched and keeps the default preview.
      await act(async () => {
        root.render(
          <TooltipProvider>
            <ReadonlyMarkdownWorkspaceViewer documentKey="run:c.markdown" value="# C" documentPath="D:/repo/docs/c.markdown" />
          </TooltipProvider>,
        );
      });
      expect(container.querySelector('[data-markdown-rendered-view="true"]')).not.toBeNull();

      // Returning to preview from the source editor goes back to the rendered view.
      await act(async () => {
        root.render(
          <TooltipProvider>
            <ReadonlyMarkdownWorkspaceViewer documentKey="run:b.md" value="# B" documentPath="D:/repo/docs/b.md" />
          </TooltipProvider>,
        );
      });
      expect(container.querySelector('[data-markdown-rendered-view="true"]')).toBeNull();
      await act(async () => {
        container.querySelector<HTMLButtonElement>('[data-testid="readonly-markdown-editor"] button')?.click();
      });
      expect(container.querySelector('[data-markdown-rendered-view="true"]')).not.toBeNull();
      expect(JSON.parse(localStorage.getItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY) ?? '{}').byExtension).toEqual({ md: 'preview' });
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('uses the shared size policy to avoid highlighting or previewing oversized documents', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <ReadonlyMarkdownWorkspaceViewer documentKey="run:large.md" value={'#'.repeat(41)} documentPath="D:/repo/run/large.md" />
          </TooltipProvider>,
        );
      });
      expect(container.querySelector('[data-markdown-rendered-view="true"]')).toBeNull();
      const editor = container.querySelector<HTMLElement>('[data-testid="readonly-markdown-editor"]');
      expect(editor?.dataset.highlight).toBe('false');
      expect(editor?.dataset.markdownMode).toBe('source');
      expect(editor?.dataset.renderedPreviewAvailable).toBe('false');
      // Oversized documents never overwrite the remembered preference.
      expect(localStorage.getItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY)).toBeNull();
    } finally {
      await act(async () => root.unmount());
    }
  });
});
