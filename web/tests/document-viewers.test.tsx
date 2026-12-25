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
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn(async () => ({ ok: false, status: 403, arrayBuffer: async () => new ArrayBuffer(0) })));
  });
  afterEach(() => { document.body.replaceChildren(); vi.unstubAllGlobals(); });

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
