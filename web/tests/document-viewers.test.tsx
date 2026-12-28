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

  it('tracks toolbar navigation and manual scrolling independently of the prefetch window', async () => {
    const numPages = 512;
    const page = { getViewport: () => ({ width: 500, height: 700 }) };
    vi.mocked(getDocument).mockReturnValue({ promise: Promise.resolve({ numPages, getPage: async () => page, destroy: vi.fn() }) } as unknown as ReturnType<typeof getDocument>);
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, arrayBuffer: async () => new ArrayBuffer(10) })));
    let reportPrefetch!: (element: Element) => void;
    vi.stubGlobal('IntersectionObserver', class {
      constructor(callback: IntersectionObserverCallback) {
        reportPrefetch = target => callback([{ target, isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver);
      }
      observe() {} disconnect() {}
    });
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      const scroller = host.querySelector<HTMLElement>('[data-pdf-scroller]')!;
      const indicator = host.querySelector('[data-pdf-page-indicator]')!;
      const [previous, next] = host.querySelectorAll<HTMLButtonElement>('button');
      vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
      Object.defineProperties(scroller, { scrollHeight: { value: numPages * 716 }, clientHeight: { value: 600 } });
      let geometryReads = 0;
      const slots = [...scroller.querySelectorAll<HTMLElement>('[data-page-number]')];
      slots.forEach((slot, index) => Object.defineProperty(slot, 'offsetTop', { get: () => { geometryReads++; return 16 + index * 716; } }));
      scroller.scrollTo = (({ top }: ScrollToOptions) => { scroller.scrollTop = top!; }) as HTMLElement['scrollTo'];
      await act(async () => { reportPrefetch(slots[0]); reportPrefetch(slots[1]); });
      for (const [button, expected] of [[next, 2], [next, 3], [previous, 2], [previous, 1]] as const) {
        await act(async () => button.click());
        expect(indicator.textContent).toBe(`${expected} / ${numPages}`);
      }
      expect(previous.disabled).toBe(true);
      geometryReads = 0;
      await act(async () => {
        scroller.scrollTop = 16 + 423 * 716 + 40;
        scroller.dispatchEvent(new Event('scroll'));
        await new Promise(requestAnimationFrame);
      });
      expect(indicator.textContent).toBe(`424 / ${numPages}`);
      expect(geometryReads).toBeLessThanOrEqual(12);
    } finally { await act(async () => root.unmount()); vi.restoreAllMocks(); }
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
      await act(async () => root.render(<PdfViewer snapshot={{ ...snapshot('pdf'), revision: { ...snapshot('pdf').revision, contentHash: 'second-document' }, previewGrant: { token: 'token-2', expiresAtMs: '9999999999999' } }} />));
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

  it('commits the first page slots before probing the remaining page sizes', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    const pageRequests: number[] = [];
    let slotsAtSecondRequest = 0;
    let finishSecond!: () => void;
    const second = new Promise<void>(resolve => { finishSecond = resolve; });
    const pdfDocument = { numPages: 3, getPage: vi.fn(async (n: number) => {
      pageRequests.push(n);
      if (n === 2) {
        slotsAtSecondRequest = host.querySelectorAll('[data-page-number]').length;
        await second;
      }
      return { getViewport: () => ({ width: 500 + n, height: 800 }) };
    }), destroy: vi.fn() };
    vi.mocked(getDocument).mockReturnValue({ promise: Promise.resolve(pdfDocument) } as unknown as ReturnType<typeof getDocument>);
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: true, arrayBuffer: async () => new ArrayBuffer(10) })));
    vi.stubGlobal('IntersectionObserver', class { observe() {} disconnect() {} });
    const widths = () => [...host.querySelectorAll<HTMLElement>('[data-page-number]')].map(el => el.style.width);
    try {
      await act(async () => root.render(<PdfViewer snapshot={snapshot('pdf')} />));
      expect(pageRequests).toEqual([1, 2]);
      expect(slotsAtSecondRequest).toBe(3);
      expect(new Set(widths()).size).toBe(1);
      await act(async () => finishSecond());
      expect(pageRequests).toEqual([1, 2, 3]);
      expect(new Set(widths()).size).toBe(3);
    } finally {
      finishSecond();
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

  it.each(['pdf', 'docx'] as const)('%s retries a refused grant, then keeps the ready view through renewal but not a document change', async format => {
    const doc = snapshot(format);
    const Viewer = format === 'pdf' ? PdfViewer : DocxViewer;
    const pdf = { numPages: 2, getPage: async () => ({ getViewport: () => ({ width: 500, height: 700 }) }), destroy: vi.fn() };
    vi.mocked(getDocument).mockReturnValue({ promise: Promise.resolve(pdf) } as unknown as ReturnType<typeof getDocument>);
    const fetchBytes = vi.fn().mockResolvedValue({ ok: true, arrayBuffer: async () => new ArrayBuffer(10) });
    fetchBytes.mockResolvedValueOnce({ ok: false, status: 403 });
    vi.stubGlobal('fetch', fetchBytes);
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    const show = (token: string, source = doc) => act(async () => root.render(<Viewer snapshot={{ ...source, previewGrant: { ...source.previewGrant, token } }} />));
    try {
      await show('denied');
      expect(host.querySelector('[role="alert"]')).not.toBeNull();
      await show('authorized');
      expect(host.querySelector('[role="alert"], [role="status"]')).toBeNull();
      const frameBody = host.querySelector('iframe')?.contentDocument?.body;
      if (format === 'pdf') {
        host.querySelector<HTMLElement>('[data-pdf-scroller]')!.scrollTo = vi.fn();
        await act(async () => host.querySelectorAll<HTMLButtonElement>('button')[1].click());
      }
      await show('renewed');
      expect(fetchBytes).toHaveBeenCalledTimes(2);
      if (format === 'pdf') {
        expect(host.querySelector('[data-pdf-page-indicator]')?.textContent).toBe('2 / 2');
        expect(pdf.destroy).not.toHaveBeenCalled();
      } else expect(host.querySelector('iframe')?.contentDocument?.body).toBe(frameBody);
      const changed = { ...doc, revision: { ...doc.revision, contentHash: 'changed' } };
      await show('renewed', changed);
      await show('renewed', { ...changed, locator: { ...doc.locator, canonicalPath: '/repo/other' } });
      expect(fetchBytes).toHaveBeenCalledTimes(4);
      if (format === 'pdf') expect(pdf.destroy).toHaveBeenCalledTimes(2);
    } finally { await act(async () => root.unmount()); }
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
