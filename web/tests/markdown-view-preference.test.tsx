/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { MarkdownViewSwitch } from '@/components/workspace/files/MarkdownViewSwitch';
import {
  DEFAULT_MARKDOWN_VIEW_MODE,
  MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY,
  defaultMarkdownEditorMode,
  loadMarkdownViewPreference,
  markdownExtensionOf,
  saveMarkdownViewPreference,
} from '@/lib/markdown-view-preference';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

function memoryStorage(initial: Record<string, string> = {}): Pick<Storage, 'getItem' | 'setItem'> & { data: Record<string, string> } {
  const data = { ...initial };
  return {
    data,
    getItem: (key) => data[key] ?? null,
    setItem: (key, value) => { data[key] = value; },
  };
}

describe('Markdown view preference', () => {
  it('defaults to preview and remembers the choice per extension only', () => {
    const storage = memoryStorage();
    expect(loadMarkdownViewPreference('README.md', storage)).toBe(DEFAULT_MARKDOWN_VIEW_MODE);
    expect(saveMarkdownViewPreference('docs/README.MD', 'source', storage)).toBe(true);
    expect(loadMarkdownViewPreference('other/notes.md', storage)).toBe('source');
    expect(loadMarkdownViewPreference('notes.markdown', storage)).toBe('preview');
    expect(loadMarkdownViewPreference('Makefile', storage)).toBe('preview');
    expect(saveMarkdownViewPreference('extensionless', 'source', storage)).toBe(false);
    expect(JSON.parse(storage.data[MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY])).toEqual({
      schemaVersion: 1,
      byExtension: { md: 'source' },
    });
    expect(defaultMarkdownEditorMode('a.md')).toBe('live-preview');
    expect(defaultMarkdownEditorMode('notes.markdown')).toBe('live-preview');
  });

  it('ignores malformed, foreign-version and unknown-value entries without touching the rest', () => {
    expect(loadMarkdownViewPreference('a.md', memoryStorage({ [MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY]: '{not json' }))).toBe('preview');
    expect(loadMarkdownViewPreference('a.md', memoryStorage({ [MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY]: JSON.stringify({ schemaVersion: 99, byExtension: { md: 'source' } }) }))).toBe('preview');
    const storage = memoryStorage({ [MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY]: JSON.stringify({ schemaVersion: 1, byExtension: { md: 'nope', markdown: 'source', '': 'source' } }) });
    expect(loadMarkdownViewPreference('a.md', storage)).toBe('preview');
    expect(loadMarkdownViewPreference('a.markdown', storage)).toBe('source');
    saveMarkdownViewPreference('a.md', 'preview', storage);
    expect(JSON.parse(storage.data[MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY])).toEqual({ schemaVersion: 1, byExtension: { markdown: 'source', md: 'preview' } });
  });

  it('survives storage being unavailable', () => {
    const throwing = { getItem: () => { throw new Error('blocked'); }, setItem: () => { throw new Error('blocked'); } };
    expect(loadMarkdownViewPreference('a.md', throwing)).toBe('preview');
    expect(saveMarkdownViewPreference('a.md', 'source', throwing)).toBe(false);
    expect(loadMarkdownViewPreference('a.md', null)).toBe('preview');
    expect(markdownExtensionOf('C:\\docs\\README.MD')).toBe('md');
  });
});

describe('Markdown view switch', () => {
  afterEach(() => document.body.replaceChildren());

  it('is a keyboard-reachable tab group that reports the mode and blocks an unavailable preview', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const onChange = vi.fn();
    try {
      await act(async () => root.render(
        <TooltipProvider>
          <MarkdownViewSwitch value="source" onChange={onChange} previewUnavailable />
        </TooltipProvider>,
      ));
      const tabs = Array.from(container.querySelectorAll<HTMLButtonElement>('[role="tab"]'));
      expect(tabs.map((tab) => tab.textContent?.trim())).toEqual(['workspace.filesPanel.markdownView.preview', 'workspace.filesPanel.markdownView.source']);
      expect(tabs.map((tab) => tab.getAttribute('aria-selected'))).toEqual(['false', 'true']);
      expect(tabs[0]?.disabled).toBe(true);
      expect(tabs[1]?.disabled).toBe(false);

      // A disabled preview cannot be activated, and the roving focus skips it.
      await act(async () => tabs[0]?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })));
      expect(onChange).not.toHaveBeenCalled();

      await act(async () => root.render(
        <TooltipProvider>
          <MarkdownViewSwitch value="source" onChange={onChange} />
        </TooltipProvider>,
      ));
      const enabled = Array.from(container.querySelectorAll<HTMLButtonElement>('[role="tab"]'));
      expect(enabled.map((tab) => tab.disabled)).toEqual([false, false]);
      // Keyboard: arrow keys move focus between tabs; Enter on the focused tab activates it.
      enabled[1]?.focus();
      await act(async () => enabled[1]?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true })));
      expect(document.activeElement).toBe(enabled[0]);
      await act(async () => enabled[0]?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })));
      // Radix tabs activate automatically when focus moves; Enter re-asserts the already-active tab.
      expect(onChange.mock.calls.map((call) => call[0])).toEqual(['preview', 'preview']);
    } finally {
      await act(async () => root.unmount());
    }
  });
});
