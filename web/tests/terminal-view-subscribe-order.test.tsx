/** @vitest-environment jsdom */
// Fix 09 (PR-46 review): TerminalView must initiate its live event
// subscription BEFORE reading the history snapshot. Reading history first
// leaves a window between the snapshot request and the listener registration
// where pty output events are lost forever: the snapshot already captured
// fewer bytes and no listener is registered to catch the tail. The mount
// effect therefore subscribes first — live chunks arriving before the
// snapshot resolves are buffered (`pendingLive`) and joined by absolute
// cursor (T14) once it lands — and only then fetches the history snapshot.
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
  // Order in which the mount effect initiates each async step. The fix
  // requires 'subscribe' to be initiated before 'history'.
  const calls: string[] = [];
  const history: Record<string, { base64: string; base: number; end: number; trimmed: boolean }> = {};
  const emit = (event: Record<string, unknown>) => {
    for (const listener of Array.from(listeners)) listener(event);
  };
  return { terms, listeners, calls, history, emit };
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
    h.calls.push('subscribe');
    h.listeners.add(listener as never);
    return Promise.resolve(() => h.listeners.delete(listener as never));
  },
  writeTerminalInput: () => Promise.resolve(),
  resizeTerminal: () => Promise.resolve(),
  getTerminalHistory: (sessionId: string) => {
    h.calls.push('history');
    return Promise.resolve(
      h.history[sessionId] ?? { base64: '', base: 0, end: 0, trimmed: false },
    );
  },
}));

describe('TerminalView subscribes before reading history (fix 09)', () => {
  beforeEach(() => {
    h.terms.length = 0;
    h.listeners.clear();
    h.calls.length = 0;
    Object.keys(h.history).forEach((key) => delete h.history[key]);
    document.body.replaceChildren();
  });

  it('initiates the event subscription before the history snapshot request', async () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root: Root = createRoot(host);
    await act(async () => root.render(<TerminalView sessionId="sess-order" />));

    expect(h.calls).toContain('subscribe');
    expect(h.calls).toContain('history');
    expect(h.calls.indexOf('subscribe')).toBeLessThan(h.calls.indexOf('history'));

    await act(async () => root.unmount());
  });

  it('captures live output emitted while the snapshot request is in flight', async () => {
    h.history['sess-gap'] = { base64: btoa('SNAP'), base: 0, end: 4, trimmed: false };
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root: Root = createRoot(host);
    await act(async () => root.render(<TerminalView sessionId="sess-gap" />));
    const term = h.terms[0];
    expect(term).toBeDefined();

    // A live chunk emitted past the snapshot cursor must survive the join:
    // buffered while the snapshot is in flight, written after it lands.
    await act(async () => {
      h.emit({ event: 'output', sessionId: 'sess-gap', base64: btoa('TAIL'), endOffset: 8 });
    });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });

    const joined = term.writes.join('');
    expect(joined).toContain('SNAP');
    expect(joined).toContain('TAIL');
    expect(joined.indexOf('SNAP')).toBeLessThan(joined.indexOf('TAIL'));

    await act(async () => root.unmount());
    delete h.history['sess-gap'];
  });
});
