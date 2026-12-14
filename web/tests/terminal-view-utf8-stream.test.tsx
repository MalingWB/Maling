/** @vitest-environment jsdom */
// Fix 10 (PR-46 review): pty output chunks must be decoded with a STATEFUL
// UTF-8 decoder (TextDecoder stream mode), not a fresh decoder per chunk.
// The backend splits the pty byte stream at arbitrary byte boundaries, so a
// multi-byte UTF-8 character (CJK, emoji) can straddle a chunk boundary:
// decoding each chunk independently emits U+FFFD replacement characters and
// mangles the continuation bytes. A single stream-mode decoder carries the
// incomplete sequence across chunks and writes the character whole.
import { describe, expect, it, beforeEach, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';
import { TerminalView } from '@/components/terminal/TerminalView';

// jsdom does not ship ResizeObserver nor opt React into the act() contract.
Object.assign(globalThis, {
  IS_REACT_ACT_ENVIRONMENT: true,
  ResizeObserver: class {
    observe() {}
    unobserve() {}
    disconnect() {}
  },
});

const h = vi.hoisted(() => {
  const terms: { writes: string[]; disposed: boolean }[] = [];
  const listeners: Set<(event: Record<string, unknown>) => void> = new Set();
  const history: Record<string, { base64: string; base: number; end: number; trimmed: boolean }> = {};
  const emit = (event: Record<string, unknown>) => {
    for (const listener of Array.from(listeners)) listener(event);
  };
  return { terms, listeners, history, emit };
});

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    writes: string[] = [];
    disposed = false;
    constructor() { h.terms.push(this); }
    loadAddon() {}
    open() {}
    onData() { return { dispose() {} }; }
    onResize() { return { dispose() {} }; }
    attachCustomKeyEventHandler() {}
    attachCustomWheelEventHandler() {}
    hasSelection() { return false; }
    getSelection() { return ''; }
    clearSelection() {}
    paste() {}
    scrollLines() {}
    buffer = { active: { viewportY: 0, length: 1 } };
    cols = 80;
    rows = 24;
    write(s: string) {
      if (!this.disposed) this.writes.push(s);
    }
    focus() {}
    dispose() { this.disposed = true; }
  },
}));

vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { loadAddon() {} fit() {} } }));

vi.mock('@/api', () => ({
  subscribeTerminalEvents: (listener: (event: unknown) => void) => {
    h.listeners.add(listener as never);
    return Promise.resolve(() => h.listeners.delete(listener as never));
  },
  writeTerminalInput: () => Promise.resolve(),
  resizeTerminal: () => Promise.resolve(),
  getTerminalHistory: (sessionId: string) =>
    Promise.resolve(
      h.history[sessionId] ?? { base64: '', base: 0, end: 0, trimmed: false },
    ),
}));

// btoa of raw UTF-8 bytes: encode the text first, then base64 the bytes.
const utf8B64 = (text: string) => btoa(String.fromCharCode(...new TextEncoder().encode(text)));

describe('TerminalView stateful UTF-8 decode across chunks (fix 10)', () => {
  beforeEach(() => {
    h.terms.length = 0;
    h.listeners.clear();
    Object.keys(h.history).forEach((key) => delete h.history[key]);
    document.body.replaceChildren();
  });

  it('joins a CJK character split across two live chunks without replacement chars', async () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root: Root = createRoot(host);
    await act(async () => root.render(<TerminalView sessionId="sess-utf8" />));
    const term = h.terms[0];
    expect(term).toBeDefined();

    // '中文' = E4 B8 AD E6 96 87. Split mid-character: chunk 1 ends with the
    // first two bytes of '中', chunk 2 carries its tail plus '文'.
    const text = 'AB中文CD';
    const bytes = new TextEncoder().encode(text);
    const splitAt = 4; // 'AB' + the first two bytes of '中'
    await act(async () => {
      h.emit({
        event: 'output',
        sessionId: 'sess-utf8',
        base64: btoa(String.fromCharCode(...bytes.subarray(0, splitAt))),
        endOffset: splitAt,
      });
      h.emit({
        event: 'output',
        sessionId: 'sess-utf8',
        base64: btoa(String.fromCharCode(...bytes.subarray(splitAt))),
        endOffset: bytes.length,
      });
    });

    const joined = term.writes.join('');
    expect(joined).toBe(text);
    expect(joined).not.toContain('\uFFFD');

    await act(async () => root.unmount());
  });

  it('joins a snapshot tail that ends mid-character with the first live chunk', async () => {
    // T14 join path: the history snapshot's byte window may also end inside a
    // multi-byte character; the same stateful decoder must carry the
    // incomplete sequence into the first post-join live chunk.
    // '你好world': 你 = E4 BD A1, 好 = E5 A5 BD. Split at 4 so the snapshot
    // window ends INSIDE '好' (after its lead byte E5) — a true mid-character
    // boundary, not a per-character boundary.
    const text = '你好world';
    const bytes = new TextEncoder().encode(text);
    const snapshotEnd = 4; // '你' complete + the lead byte of '好'
    h.history['sess-utf8-snap'] = {
      base64: btoa(String.fromCharCode(...bytes.subarray(0, snapshotEnd))),
      base: 0,
      end: snapshotEnd,
      trimmed: false,
    };
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root: Root = createRoot(host);
    await act(async () => root.render(<TerminalView sessionId="sess-utf8-snap" />));
    const term = h.terms[0];
    expect(term).toBeDefined();

    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    await act(async () => {
      h.emit({
        event: 'output',
        sessionId: 'sess-utf8-snap',
        base64: btoa(String.fromCharCode(...bytes.subarray(snapshotEnd))),
        endOffset: bytes.length,
      });
    });

    const joined = term.writes.join('');
    expect(joined).toBe(text);
    expect(joined).not.toContain('\uFFFD');

    await act(async () => root.unmount());
    delete h.history['sess-utf8-snap'];
  });
});
