/** @vitest-environment jsdom */

import { act, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { WorkspaceFileEditor } from '@/components/workspace/files/WorkspaceFileEditor';
import { RICH_MARKDOWN_MAX_BYTES } from '@/components/workspace/files/rich-markdown/limits';
import { MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY } from '@/lib/markdown-view-preference';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

// The first test transforms the Tiptap chunk tree under vitest; later ones reuse it.
const EDITOR_LOAD_TIMEOUT = 30_000;

beforeEach(() => {
  window.localStorage.clear();
  // jsdom has no layout: ProseMirror's scroll-into-view reads range geometry that only exists in a browser.
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
  Element.prototype.scrollIntoView = () => undefined;
});
afterEach(() => { document.body.replaceChildren(); vi.restoreAllMocks(); });

async function until(condition: () => boolean, what: string, timeoutMs = 8_000) {
  const deadline = Date.now() + timeoutMs;
  while (!condition()) {
    if (Date.now() > deadline) throw new Error(`not reached: ${what}`);
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 25)); });
  }
}

type EditorMode = 'live-preview' | 'source';

/** The editor's Markdown mode lives in the host (the document store), so the harness owns it like the app does. */
function Harness({ value }: { value: string }) {
  const [mode, setMode] = useState<EditorMode>('source');
  return (
    <TooltipProvider>
      <WorkspaceFileEditor
        documentKey="md-rich"
        value={value}
        editable
        language="markdown"
        highlight={false}
        contentRevision={1}
        target={null}
        targetRevision={0}
        onChange={() => undefined}
        onSave={() => undefined}
        initialStateJson={null}
        onPersistState={() => undefined}
        quoteLabel="README.md"
        markdownMode={mode}
        onMarkdownModeChange={setMode}
      />
    </TooltipProvider>
  );
}

const option = (host: HTMLElement, mode: string) => host.querySelector<HTMLElement>(`[data-markdown-view-option="${mode}"]`);
/** Outside 编辑 the segmented switch shows the options; inside it the compact mode menu holds them. */
const choose = async (host: HTMLElement, mode: string) => {
  const direct = option(host, mode);
  if (direct) {
    await act(async () => direct.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })));
    return;
  }
  await act(async () => host.querySelector<HTMLElement>('[data-markdown-view-menu="true"]')!.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })));
  await until(() => !!document.querySelector(`[role="menuitemradio"][data-markdown-view-option="${mode}"]`), `mode menu shows ${mode}`);
  await act(async () => { (document.querySelector(`[role="menuitemradio"][data-markdown-view-option="${mode}"]`) as HTMLElement).click(); });
};
const preference = () => JSON.parse(window.localStorage.getItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY) ?? '{}');

it('offers 编辑 for an editable Markdown file, opens the rich editor on demand and remembers the choice', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    await act(async () => root.render(<Harness value={'# Notes\n\nHello world'} />));
    // The button requests admission; the unchecked source has not mounted a rich editor.
    await until(() => option(host, 'rich')?.disabled === false, 'admission can be requested');
    expect(host.querySelector('[data-rich-markdown-editor]')).toBeNull();

    await choose(host, 'rich');
    await until(() => !!host.querySelector('[data-rich-markdown-editor] .gb-rich-markdown h1'), 'rich editor opened');
    // The segmented switch gives way to a compact mode menu that names the current mode.
    expect(option(host, 'rich')).toBeNull();
    expect(host.querySelector('[data-markdown-view-menu="true"]')?.textContent).toContain('workspace.filesPanel.markdownView.rich');
    expect(host.querySelector('[data-editor-host="true"]')?.classList.contains('hidden')).toBe(true);
    expect(host.querySelector('.gb-rich-markdown p')?.textContent).toBe('Hello world');
    expect(preference()).toEqual({ schemaVersion: 1, byExtension: { md: 'rich' } });

    // 源码 restores the CodeMirror host and records the choice.
    await choose(host, 'source');
    await until(() => host.querySelector('[data-rich-markdown-editor]') === null, 'rich editor closed on 源码');
    expect(host.querySelector('[data-editor-host="true"]')?.classList.contains('hidden')).toBe(false);
    expect(host.querySelector('[data-markdown-view-menu="true"]')).toBeNull();
    expect(option(host, 'source')?.getAttribute('data-state')).toBe('active');
    expect(preference().byExtension).toEqual({ md: 'source' });

    // Back to 编辑 after a completed transition, then a later file of the same extension reopens on it.
    await choose(host, 'rich');
    await until(() => !!host.querySelector('[data-rich-markdown-editor]'), 'rich editor reopened');
    const later = document.body.appendChild(document.createElement('div'));
    const laterRoot = createRoot(later);
    try {
      await act(async () => laterRoot.render(<Harness value={'# Again\n\nBody'} />));
      await until(() => !!later.querySelector('[data-rich-markdown-editor] .gb-rich-markdown h1'), 'later file reopened rich');
    } finally {
      await act(async () => laterRoot.unmount());
      later.remove();
    }
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
}, EDITOR_LOAD_TIMEOUT);

it('keeps 编辑 visible but disabled with the reason when the file cannot round-trip losslessly', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    // Link reference definitions would be dropped; the file stays on 预览｜源码.
    await act(async () => root.render(<Harness value={'See [docs][d].\n\n[d]: https://example.com "Docs"\n'} />));
    await until(() => option(host, 'rich')?.disabled === false, 'admission can be requested');
    expect(host.querySelector('[data-rich-markdown-editor]')).toBeNull();
    await choose(host, 'rich');
    await until(() => option(host, 'rich')?.getAttribute('data-markdown-view-option-unavailable') === 'unavailable-lossless', 'requested lossless check refused the file');
    expect(option(host, 'rich')!.disabled).toBe(true);
    await choose(host, 'rich');
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 100)); });
    expect(host.querySelector('[data-rich-markdown-editor]')).toBeNull();
    expect(host.querySelector('[data-editor-host="true"]')?.classList.contains('hidden')).toBe(false);
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
}, EDITOR_LOAD_TIMEOUT);

it('refuses 编辑 for oversized documents before loading the editor', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    await act(async () => root.render(<Harness value={`${'x'.repeat(RICH_MARKDOWN_MAX_BYTES + 1)}\n`} />));
    await until(() => option(host, 'rich')?.getAttribute('data-markdown-view-option-unavailable') === 'unavailable-size', 'size refusal');
    expect(option(host, 'rich')!.disabled).toBe(true);
    expect(host.querySelector('[data-rich-markdown-editor]')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
}, EDITOR_LOAD_TIMEOUT);

it('never offers 编辑 for HTML documents, which keep 预览｜源码', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    await act(async () => root.render(
      <TooltipProvider>
        <WorkspaceFileEditor
          documentKey="html" value="<p>hi</p>" editable language="html" highlight={false} contentRevision={1} target={null} targetRevision={0}
          onChange={() => undefined} onSave={() => undefined} initialStateJson={null} onPersistState={() => undefined}
          quoteLabel="index.html" onOpenInBrowser={() => undefined}
        />
      </TooltipProvider>,
    ));
    await until(() => !!option(host, 'preview'), 'html switch rendered');
    expect(option(host, 'rich')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
}, EDITOR_LOAD_TIMEOUT);
