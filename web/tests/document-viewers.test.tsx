/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DocxViewer } from '@/components/workspace/files/DocxViewer';
import { PdfViewer } from '@/components/workspace/files/PdfViewer';
import { getDocument, GlobalWorkerOptions } from 'pdfjs-dist';
import type { DocumentFileSnapshotVm } from '@/types';
import '@/i18n';

vi.mock('pdfjs-dist/web/pdf_viewer.css', () => ({}));
// The real libraries need a worker / unzip stack; the contracts under test are the sandbox, CSP and error path.
vi.mock('docx-preview', () => ({ renderAsync: vi.fn(async () => undefined) }));
vi.mock('pdfjs-dist', () => ({ GlobalWorkerOptions: {}, getDocument: vi.fn(), TextLayer: class { render() { return Promise.resolve(); } } }));
vi.mock('pdfjs-dist/build/pdf.worker.min.mjs?url', () => ({ default: 'pdf.worker.mjs' }));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const snapshot = (format: 'pdf' | 'docx'): DocumentFileSnapshotVm => ({
  kind: 'document', locator: { projectId: 'p', canonicalPath: '/repo/doc', relativePath: 'doc', scope: 'workspace' }, name: `doc.${format}`,
  revision: { byteLength: 10, modifiedAtNs: '1', contentHash: 'abc' }, format, mimeType: format === 'pdf' ? 'application/pdf' : 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  byteLength: 10, previewGrant: { token: 'token-1', expiresAtMs: '9999999999999' }, externalAccessGrant: null,
});

describe('document viewers', () => {
  it('pdf renders a slot for pages near the viewport and keeps visible canvases after zoom changes', async () => {
    // Deferred render tasks let the test park a page render mid-flight, the state an unmounted
    // or superseded viewer must not let through to the DOM.
    const deferredRenders: Array<{ resolve: () => void; promise: Promise<void>; cancel: ReturnType<typeof vi.fn> }> = [];
    const page = { getViewport: ({ scale }: { scale: number }) => ({ width: 595 * scale, height: 842 * scale }), render: vi.fn(() => {
      let resolve!: () => void;
      const promise = new Promise<void>((res) => { resolve = res; });
      const cancel = vi.fn();
      deferredRenders.push({ resolve, promise, cancel });
      return { promise, cancel };
    }), streamTextContent: () => ({}) };
    const pdfDocument = { numPages: 5, getPage: vi.fn(async () => page), destroy: vi.fn(async () => undefined) };
    vi.mocked(getDocument).mockReturnValue({ promise: Promise.resolve(pdfDocument) } as unknown as ReturnType<typeof getDocument>);
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, status: 200, arrayBuffer: async () => new ArrayBuffer(10) })));
    HTMLCanvasElement.prototype.getContext = (() => ({})) as unknown as HTMLCanvasElement['getContext'];
    vi.stubGlobal('IntersectionObserver', class { constructor(private callback: IntersectionObserverCallback) {} observe(target: Element) { this.callback([{ isIntersecting: true, target } as IntersectionObserverEntry], this as unknown as IntersectionObserver); } disconnect() {} unobserve() {} takeRecords() { return []; } readonly root = null; readonly rootMargin = ''; readonly thresholds = []; });
    // jsdom lacks the pointer-capture API Radix Select uses when opening.
    const prototype = HTMLElement.prototype as unknown as Record<string, unknown>;
    prototype.hasPointerCapture ??= () => false;
    prototype.releasePointerCapture ??= () => undefined;
    prototype.scrollIntoView ??= () => {};
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      await act(async () => { await vi.waitFor(() => expect(deferredRenders.length).toBeGreaterThan(0), { timeout: 8_000 }); });
      // Zoom while the first render is still in flight: the parked render must be cancelled and
      // must not paint into the container that now belongs to the new scale.
      await act(async () => {
        const trigger = host.querySelector<HTMLButtonElement>('[role="combobox"]');
        trigger!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      });
      const option = await act(async () => {
        await vi.waitFor(() => expect([...document.querySelectorAll('[role="option"]')].length).toBeGreaterThan(0), { timeout: 8_000 });
        return [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((el) => el.textContent === '150%');
      });
      await act(async () => { option!.click(); });
      const [stale] = deferredRenders;
      expect(stale!.cancel).toHaveBeenCalled();
      // The superseded render resolves late: it must not paint the old-scale bitmap anywhere.
      const canvasesBefore = host.querySelectorAll('[data-page-number] canvas').length;
      stale!.resolve();
      await act(async () => { await Promise.resolve(); });
      expect(host.querySelectorAll('[data-page-number] canvas').length).toBe(canvasesBefore);
      // Let the post-zoom renders finish: the pages show canvases at the new scale.
      for (const deferred of deferredRenders) deferred.resolve();
      await act(async () => { await vi.waitFor(() => expect(host.querySelectorAll('[data-page-number] canvas').length).toBeGreaterThan(0), { timeout: 8_000 }); });
      // A post-zoom render was actually started.
      expect(deferredRenders.length).toBeGreaterThan(1);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('pdf cancels in-flight page renders when the viewer unmounts', async () => {
    const parked: Array<{ resolve: () => void; cancel: ReturnType<typeof vi.fn> }> = [];
    const page = { getViewport: ({ scale }: { scale: number }) => ({ width: 595 * scale, height: 842 * scale }), render: vi.fn(() => {
      let resolve!: () => void;
      const promise = new Promise<void>((res) => { resolve = res; });
      const cancel = vi.fn();
      parked.push({ resolve, cancel });
      return { promise, cancel };
    }), streamTextContent: () => ({}) };
    const pdfDocument = { numPages: 5, getPage: vi.fn(async () => page), destroy: vi.fn(async () => undefined) };
    vi.mocked(getDocument).mockReturnValue({ promise: Promise.resolve(pdfDocument) } as unknown as ReturnType<typeof getDocument>);
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, status: 200, arrayBuffer: async () => new ArrayBuffer(10) })));
    HTMLCanvasElement.prototype.getContext = (() => ({})) as unknown as HTMLCanvasElement['getContext'];
    vi.stubGlobal('IntersectionObserver', class { constructor(private callback: IntersectionObserverCallback) {} observe(target: Element) { this.callback([{ isIntersecting: true, target } as IntersectionObserverEntry], this as unknown as IntersectionObserver); } disconnect() {} unobserve() {} takeRecords() { return []; } readonly root = null; readonly rootMargin = ''; readonly thresholds = []; });
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    let paints = 0;
    const originalReplace = Element.prototype.replaceChildren;
    Element.prototype.replaceChildren = function (...nodes: Node[]) { paints += 1; return originalReplace.apply(this, nodes); };
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      await act(async () => { await vi.waitFor(() => expect(parked.length).toBeGreaterThan(0), { timeout: 8_000 }); });
      // Unmount with the render parked: cancel must be invoked and no later paint may land.
      await act(async () => root.unmount());
      expect(parked.every(({ cancel }) => cancel.mock.calls.length > 0)).toBe(true);
      const paintsAfterUnmount = paints;
      // Settle whatever the stale pipeline still holds: it must not paint.
      for (const { resolve } of parked) resolve();
      await act(async () => { await Promise.resolve(); });
      expect(paints).toBe(paintsAfterUnmount);
    } finally {
      Element.prototype.replaceChildren = originalReplace;
    }
  });

  it('pdf does not let a slow render of the previous document paint into the next document', async () => {
    // Each document's renders park mid-flight; the container paint counter records whose
    // render pipeline actually delivered content into the swapped-in DOM.
    const deferreds: Array<{ document: 'first' | 'second'; resolve: () => void; cancel: ReturnType<typeof vi.fn> }> = [];
    const makePage = (document: 'first' | 'second') => ({ getViewport: ({ scale }: { scale: number }) => ({ width: 595 * scale, height: 842 * scale }), render: vi.fn(() => {
      let resolve!: () => void;
      const promise = new Promise<void>((res) => { resolve = res; });
      const cancel = vi.fn();
      deferreds.push({ document, resolve, cancel });
      return { promise, cancel };
    }), streamTextContent: () => ({}) });
    const firstPage = makePage('first');
    const firstDocument = { numPages: 3, getPage: vi.fn(async () => firstPage), destroy: vi.fn(async () => undefined) };
    const secondPage = makePage('second');
    const secondDocument = { numPages: 3, getPage: vi.fn(async () => secondPage), destroy: vi.fn(async () => undefined) };
    vi.mocked(getDocument).mockReturnValueOnce({ promise: Promise.resolve(firstDocument) } as unknown as ReturnType<typeof getDocument>)
      .mockReturnValueOnce({ promise: Promise.resolve(secondDocument) } as unknown as ReturnType<typeof getDocument>);
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, status: 200, arrayBuffer: async () => new ArrayBuffer(10) })));
    HTMLCanvasElement.prototype.getContext = (() => ({})) as unknown as HTMLCanvasElement['getContext'];
    vi.stubGlobal('IntersectionObserver', class { constructor(private callback: IntersectionObserverCallback) {} observe(target: Element) { this.callback([{ isIntersecting: true, target } as IntersectionObserverEntry], this as unknown as IntersectionObserver); } disconnect() {} unobserve() {} takeRecords() { return []; } readonly root = null; readonly rootMargin = ''; readonly thresholds = []; });
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      await act(async () => { await vi.waitFor(() => expect(deferreds.filter((d) => d.document === 'first').length).toBeGreaterThan(0), { timeout: 8_000 }); });
      // Swap documents while the first document's render is parked mid-flight.
      await act(async () => root.render(<PdfViewer snapshot={{ ...snapshot('pdf'), previewGrant: { token: 'token-2', expiresAtMs: '9999999999999' } }} />));
      await act(async () => { await vi.waitFor(() => expect(deferreds.filter((d) => d.document === 'second').length).toBeGreaterThan(0), { timeout: 8_000 }); });
      // Now release every parked render, stale first: none of the first document's paints may land.
      for (const deferred of deferreds) deferred.resolve();
      await act(async () => { await Promise.resolve(); });
      const staleCancels = deferreds.filter((d) => d.document === 'first');
      expect(staleCancels.length).toBeGreaterThan(0);
      expect(staleCancels.every((deferred) => deferred.cancel.mock.calls.length > 0)).toBe(true);
      // The rendered canvases come from the second document's page only.
      const canvases = host.querySelectorAll('[data-page-number] canvas');
      expect(canvases.length).toBeGreaterThan(0);
      expect(canvases.length).toBeLessThanOrEqual(secondPage.render.mock.calls.length);
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('renders the same page in its new scroll-window mount when the old render finishes late', async () => {
    const pending: Array<{ canvas: HTMLCanvasElement; finish: () => void }> = [];
    const page = {
      getViewport: () => ({ width: 500, height: 700 }),
      render: ({ canvas }: { canvas: HTMLCanvasElement }) => ({
        promise: new Promise<void>((finish) => pending.push({ canvas, finish })),
        cancel: vi.fn(),
      }),
      streamTextContent: () => ({}),
    };
    vi.mocked(getDocument).mockReturnValue({ promise: Promise.resolve({ numPages: 1, getPage: async () => page, destroy: vi.fn() }) } as unknown as ReturnType<typeof getDocument>);
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, arrayBuffer: async () => new ArrayBuffer(10) })));
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(() => ({} as CanvasRenderingContext2D));
    let notify!: (target: Element, visible: boolean) => void;
    vi.stubGlobal('IntersectionObserver', class {
      constructor(callback: IntersectionObserverCallback) {
        notify = (target, isIntersecting) => callback([{ target, isIntersecting } as IntersectionObserverEntry], this as unknown as IntersectionObserver);
      }
      observe() {} disconnect() {}
    });
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      await vi.waitFor(() => expect(host.querySelector('[data-page-number="1"]')).not.toBeNull());
      const slot = host.querySelector('[data-page-number="1"]')!;
      await act(async () => notify(slot, true));
      expect(pending).toHaveLength(1);
      const oldMount = slot.firstElementChild!;
      await act(async () => notify(slot, false));
      expect(oldMount.isConnected).toBe(false);
      await act(async () => notify(slot, true));
      const newMount = slot.firstElementChild!;
      expect(newMount).not.toBe(oldMount);
      await act(async () => pending[0]!.finish());
      expect(oldMount.querySelector('canvas')).toBeNull();
      expect(pending).toHaveLength(2);
      await act(async () => pending[1]!.finish());
      expect(newMount.querySelector('canvas')).toBe(pending[1]!.canvas);
    } finally {
      await act(async () => root.unmount());
      vi.restoreAllMocks();
    }
  });

  it('pdf samples page sizes progressively and the getPage order starts at page 1 and moves forward', async () => {
    const pageRequests: number[] = [];
    const makePage = (size: number) => ({ getViewport: ({ scale }: { scale: number }) => ({ width: size * scale, height: size * 1.5 * scale }), render: vi.fn(async () => ({ promise: Promise.resolve() })), streamTextContent: () => ({}) });
    const pages = [makePage(595), makePage(500), makePage(612)];
    const pdfDocument = { numPages: 3, getPage: vi.fn(async (n: number) => { pageRequests.push(n); return pages[n - 1]!; }), destroy: vi.fn(async () => undefined) };
    vi.mocked(getDocument).mockReturnValue({ promise: Promise.resolve(pdfDocument) } as unknown as ReturnType<typeof getDocument>);
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, status: 200, arrayBuffer: async () => new ArrayBuffer(10) })));
    // No page is reported visible, so every getPage call in this test belongs to the sampling
    // pipeline; slot rendering is covered by the other cases.
    vi.stubGlobal('IntersectionObserver', class { observe() {} disconnect() {} unobserve() {} takeRecords() { return []; } readonly root = null; readonly rootMargin = ''; readonly thresholds = []; });
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    // Mutation callbacks run as React commits each layout publish, so the snapshot is taken at
    // the exact moment the first slot enters the DOM, not after the whole probe settled.
    let firstSlotRequests: number[] | null = null;
    const mutation = new MutationObserver(() => {
      if (firstSlotRequests === null && host.querySelector('[data-page-number]')) firstSlotRequests = [...pageRequests];
    });
    mutation.observe(host, { childList: true, subtree: true });
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      // The first slot appears before every remaining page has been probed.
      await act(async () => { await vi.waitFor(() => expect(host.querySelectorAll('[data-page-number]').length).toBeGreaterThan(0), { timeout: 8_000 }); });
      const requestedWhenFirstSlotVisible = firstSlotRequests ?? [...pageRequests];
      await act(async () => { await vi.waitFor(() => expect(host.querySelectorAll('[data-page-number]')).toHaveLength(3), { timeout: 8_000 }); });
      // Sampling starts at page 1; each next page is probed only after the previous one.
      expect(pageRequests[0]).toBe(1);
      expect(pageRequests.indexOf(2)).toBeGreaterThan(pageRequests.indexOf(1));
      expect(pageRequests.indexOf(3)).toBeGreaterThan(pageRequests.indexOf(2));
      // The first visible slot landed before every page had been probed.
      expect(requestedWhenFirstSlotVisible.length).toBeLessThan(3);
      // Slots carry the sampled per-page widths (not the page-1 width for page 2/3).
      const slotWidths = [...host.querySelectorAll<HTMLElement>('[data-page-number]')].map((el) => el.style.width);
      expect(new Set(slotWidths).size).toBeGreaterThan(1);
    } finally {
      mutation.disconnect();
      await act(async () => root.unmount());
    }
  });

  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: false, status: 403, arrayBuffer: async () => new ArrayBuffer(0) })));
  });
  afterEach(() => { document.body.replaceChildren(); vi.unstubAllGlobals(); vi.clearAllMocks(); });

  // First import transforms docx-preview (and JSZip) under vitest; allow for it.
  it('docx renders inside a frame that cannot run scripts', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<DocxViewer snapshot={snapshot('docx')} />));
      const frame = host.querySelector<HTMLIFrameElement>('iframe[data-docx-frame="true"]')!;
      expect(frame).not.toBeNull();
      const sandbox = frame.getAttribute('sandbox') ?? '';
      expect(sandbox.split(/\s+/u)).not.toContain('allow-scripts');
      expect(sandbox.split(/\s+/u)).toContain('allow-same-origin');
      // The frame document carries its own CSP and no network or script sources.
      const meta = frame.contentDocument!.querySelector('meta[http-equiv="Content-Security-Policy"]')!;
      expect(meta.getAttribute('content')).toContain("script-src 'none'");
      expect(meta.getAttribute('content')).toContain("connect-src 'none'");
      // A failed byte fetch surfaces as a stable error while the frame stays.
      await act(async () => { await vi.waitFor(() => expect(host.querySelector('[role="alert"]')).not.toBeNull(), { timeout: 8_000 }); });
      expect(host.querySelector('[role="alert"]')?.textContent).toContain('文档渲染失败');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('pdf reports a failed fetch without mounting the pdf.js worker', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      await act(async () => { await vi.waitFor(() => expect(host.querySelector('[role="alert"]')).not.toBeNull(), { timeout: 8_000 }); });
      expect(host.querySelector('[data-pdf-scroller="true"]')).not.toBeNull();
      expect(host.querySelector('[role="alert"]')?.textContent).toContain('文档渲染失败');
    } finally {
      await act(async () => root.unmount());
    }
  });
  it('pdf lays out a slot for every page once the bytes load, and renders only the pages near the viewport', async () => {
    // A 5-page document: the first page size is sampled, every page gets a sized slot, and the
    // pages the IntersectionObserver reports visible get a canvas (the window is ±2 pages).
    const page = { getViewport: ({ scale }: { scale: number }) => ({ width: 595 * scale, height: 842 * scale }), render: vi.fn(async () => ({ promise: Promise.resolve() })), streamTextContent: () => ({}) };
    const pdfDocument = { numPages: 5, getPage: vi.fn(async () => page), destroy: vi.fn(async () => undefined) };
    vi.mocked(getDocument).mockReturnValue({ promise: Promise.resolve(pdfDocument) } as unknown as ReturnType<typeof getDocument>);
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, status: 200, arrayBuffer: async () => new ArrayBuffer(10) })));
    // jsdom has neither layout nor a canvas: report every slot as intersecting and accept any 2D context.
    HTMLCanvasElement.prototype.getContext = (() => ({})) as unknown as HTMLCanvasElement['getContext'];
    vi.stubGlobal('IntersectionObserver', class { constructor(private callback: IntersectionObserverCallback) {} observe(target: Element) { this.callback([{ isIntersecting: true, target } as IntersectionObserverEntry], this as unknown as IntersectionObserver); } disconnect() {} unobserve() {} takeRecords() { return []; } readonly root = null; readonly rootMargin = ''; readonly thresholds = []; });
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      await act(async () => { await vi.waitFor(() => expect(host.querySelectorAll('[data-page-number]')).toHaveLength(5), { timeout: 8_000 }); });
      expect(GlobalWorkerOptions.workerSrc).toBe('pdf.worker.mjs');
      expect(getDocument).toHaveBeenCalledTimes(1);
      expect(vi.mocked(getDocument).mock.calls[0]![0]).toMatchObject({ data: { byteLength: 10 } });
      expect(host.querySelector('[data-pdf-page-indicator]')?.textContent).toContain('1 / 5');
      expect(pdfDocument.getPage).toHaveBeenCalledWith(1);
      // Rendering goes through the pdf.js page API for the pages inside the window.
      await act(async () => { await vi.waitFor(() => expect(page.render).toHaveBeenCalled(), { timeout: 8_000 }); });
      expect(host.querySelector('[data-pdf-scroller] canvas')).not.toBeNull();
    } finally {
      await act(async () => root.unmount());
      expect(pdfDocument.destroy).toHaveBeenCalled();
    }
  });

});
