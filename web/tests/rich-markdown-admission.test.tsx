/** @vitest-environment jsdom */

import { act, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { WorkspaceFileEditor } from '@/components/workspace/files/WorkspaceFileEditor';
import { MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY } from '@/lib/markdown-view-preference';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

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

it('withdraws admission synchronously when the current text or writability changes', async () => {
  const pending: Array<() => void> = [];
  vi.stubGlobal('requestIdleCallback', (check: () => void) => pending.push(check));
  vi.stubGlobal('cancelIdleCallback', () => undefined);
  window.localStorage.setItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY, JSON.stringify({schemaVersion: 1, byExtension: {md: 'rich'}}));
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    await act(async () => root.render(<Harness value="# Safe" />));
    await act(async () => pending.splice(0).forEach((check) => check()));
    await until(() => !!host.querySelector('.gb-rich-markdown'), 'admitted');
    await act(async () => root.render(<Harness value={'See [x][x].\n\n[x]: local\n[unused]: extra'} />));
    expect(host.querySelector('.gb-rich-markdown')).toBeNull();
    await act(async () => root.render(<Harness value="# Other" editable={false} />));
    await act(async () => pending.splice(0).forEach((check) => check()));
    expect(host.querySelector('[contenteditable="true"]')).toBeNull();
    expect(richTrigger(host)).toBeNull();
  } finally { await act(async () => root.unmount()); vi.unstubAllGlobals(); }
}, EDITOR_LOAD_TIMEOUT);

type EditorMode = 'live-preview' | 'source';

interface HarnessOptions {
  editable?: boolean;
  value: string;
  initialMode?: EditorMode;
}

/** The editor's Markdown mode lives in the host (the document store), so the harness owns it like the app does. */
function Harness({ value, editable = true, initialMode = 'source' }: HarnessOptions) {
  const [mode, setMode] = useState<EditorMode>(initialMode);
  return (
    <TooltipProvider>
      <WorkspaceFileEditor
        documentKey="md-rich"
        value={value}
        editable={editable}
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

const richTrigger = (host: HTMLElement) => host.querySelector<HTMLButtonElement>('[data-markdown-view-option="rich"]');
it('a remembered rich preference does not open the rich editor before the lossless check admits the document', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    window.localStorage.setItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY, JSON.stringify({
      schemaVersion: 1,
      byExtension: { md: 'rich' },
    }));
    // Link reference definitions would be dropped by the rich editor: the check must refuse.
    const lossy = 'See [docs][d].\n\n[d]: https://example.com "Docs"\n';
    await act(async () => root.render(<Harness value={lossy} />));
    await until(() => richTrigger(host)?.getAttribute('data-markdown-view-option-unavailable') === 'unavailable-lossless', 'lossless refusal recorded');
    // Not in the rich editor: the CodeMirror host stayed mounted instead.
    expect(host.querySelector('[data-rich-markdown-editor]')).toBeNull();
    await until(() => !!host.querySelector('[data-editor-host="true"]'), 'CodeMirror host mounted');
    expect(richTrigger(host)?.disabled).toBe(true);
    expect(richTrigger(host)?.getAttribute('data-markdown-view-option-unavailable')).toBe('unavailable-lossless');
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
}, EDITOR_LOAD_TIMEOUT);

it('a read-only host never mounts an editable rich surface, even with a remembered rich preference', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    window.localStorage.setItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY, JSON.stringify({
      schemaVersion: 1,
      byExtension: { md: 'rich' },
    }));
    await act(async () => root.render(<Harness value={'# Notes\n\nHello world'} editable={false} />));
    // The read-only CodeMirror host mounts once the Markdown language extension resolves.
    await until(() => !!host.querySelector('[data-editor-host="true"]'), 'read-only editor host mounted');
    // Rich is not offered at all for read-only documents (only 预览｜源码).
    expect(host.querySelector('[data-markdown-view-option="rich"]')).toBeNull();
    // No Tiptap surface anywhere in the DOM; the read-only CodeMirror host is what renders.
    expect(host.querySelector('[contenteditable="true"]')).toBeNull();
    expect(host.querySelector('.gb-rich-markdown')).toBeNull();
    expect(host.querySelector('[data-editor-host="true"]')).not.toBeNull();
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
}, EDITOR_LOAD_TIMEOUT);

it('a lossless document opens rich once the idle check has admitted it', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    window.localStorage.setItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY, JSON.stringify({
      schemaVersion: 1,
      byExtension: { md: 'rich' },
    }));
    await act(async () => root.render(<Harness value={'# Notes\n\nHello world'} />));
    // The rich editor mounts only after the idle eligibility check confirms the document.
    await until(() => !!host.querySelector('[data-rich-markdown-editor] .gb-rich-markdown h1'), 'rich editor opened after admission');
    expect(host.querySelector('.gb-rich-markdown[contenteditable="true"]')).not.toBeNull();
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
}, EDITOR_LOAD_TIMEOUT);
