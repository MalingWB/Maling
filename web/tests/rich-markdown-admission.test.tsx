/** @vitest-environment jsdom */

import { act, useState } from 'react';
import { createRoot } from 'react-dom/client';
import type { Editor } from '@tiptap/core';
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

it('does not run admission for source edits; the rich switch checks the latest text only on request', async () => {
  const codec = await import('@/components/workspace/files/rich-markdown/round-trip');
  const check = vi.spyOn(codec, 'richMarkdownEligibility');
  const pending: Array<() => void> = [];
  vi.stubGlobal('requestIdleCallback', (callback: () => void) => pending.push(callback));
  vi.stubGlobal('cancelIdleCallback', () => undefined);
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const flushIdle = () => act(async () => { pending.splice(0).forEach((callback) => callback()); });
  const request = () => act(async () => { richTrigger(host)!.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 })); });
  try {
    const lossy = 'See [docs][d].\n\n[d]: documentation';
    for (const value of ['Draft', 'Draft title', lossy]) {
      await act(async () => root.render(<Harness value={value} />));
      await flushIdle();
    }
    expect(check).not.toHaveBeenCalled();
    // A source change between the request and the idle callback cancels the old intent.
    await act(async () => root.render(<Harness value="Stale but lossless" />));
    await request();
    await act(async () => root.render(<Harness value={lossy} />));
    await flushIdle();
    expect(check).not.toHaveBeenCalled();
    expect(host.querySelector('.gb-rich-markdown')).toBeNull();
    await request();
    await flushIdle();
    await until(() => richTrigger(host)?.dataset.markdownViewOptionUnavailable === 'unavailable-lossless', 'current lossy document refused');
    expect(check.mock.calls).toEqual([[lossy]]);
    await act(async () => root.render(<Harness value="Safe now" />));
    await flushIdle();
    expect(check).toHaveBeenCalledTimes(1);
    expect(richTrigger(host)?.disabled).toBe(false);
    await request();
    await flushIdle();
    await until(() => !!host.querySelector('.gb-rich-markdown'), 'manual entry');
    expect(check.mock.calls).toEqual([[lossy], ['Safe now']]);
    expect(JSON.parse(window.localStorage.getItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY)!).byExtension.md).toBe('rich');
  } finally { await act(async () => root.unmount()); vi.unstubAllGlobals(); }
}, EDITOR_LOAD_TIMEOUT);

it('does not reuse an unmounted editor’s own-output exemption after an external replacement', async () => {
  window.localStorage.setItem(MARKDOWN_VIEW_PREFERENCE_STORAGE_KEY, JSON.stringify({ schemaVersion: 1, byExtension: { md: 'rich' } }));
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const onChange = vi.fn();
  const render = (value: string) => act(async () => root.render(<Harness value={value} onChange={onChange} />));
  const surface = () => host.querySelector<HTMLElement & { editor: Editor }>('.gb-rich-markdown');
  try {
    await render('Original');
    await until(() => !!surface(), 'rich preference admitted');
    const editor = surface()!.editor;
    await act(async () => { editor.view.dispatch(editor.state.tr.insertText('Edited', 1, 9)); });
    const ownOutput = onChange.mock.lastCall![0];
    await render(ownOutput);
    expect(surface()!.editor).toBe(editor);
    await render('See [^note]');
    expect(surface()).toBeNull();
    await render(ownOutput);
    expect(surface()).toBeNull();
    expect(richTrigger(host)?.disabled).toBe(false);
  } finally { await act(async () => root.unmount()); }
}, EDITOR_LOAD_TIMEOUT);

type EditorMode = 'live-preview' | 'source';

interface HarnessOptions {
  editable?: boolean;
  value: string;
  initialMode?: EditorMode;
  onChange?: (value: string) => void;
}

/** The editor's Markdown mode lives in the host (the document store), so the harness owns it like the app does. */
function Harness({ value, editable = true, initialMode = 'source', onChange = () => undefined }: HarnessOptions) {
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
        onChange={onChange}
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
