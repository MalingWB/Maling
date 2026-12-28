import { ChevronLeft, ChevronRight, LoaderCircle } from 'lucide-react';
import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { useTranslation } from 'react-i18next';
import { workspaceFilePreviewUrl } from '@/api';
import { Button } from '@/components/ui/button';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { cn } from '@/lib/utils';
import { workspaceFileErrorMessage } from '@/lib/workspace-file-errors';
import { documentPreviewKey, useDocumentPreviewLoad, type DocumentViewerProps } from './document-preview-session';
import * as pdfjs from 'pdfjs-dist';
import type { PDFDocumentProxy } from 'pdfjs-dist';
import workerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url';
import 'pdfjs-dist/web/pdf_viewer.css';

// This component is itself a lazy chunk, so pdf.js and its worker URL load with it; the worker
// script stays a separate asset that pdf.js fetches when a document is opened.
pdfjs.GlobalWorkerOptions.workerSrc = workerUrl;

const ZOOM_LEVELS = [0.5, 0.75, 1, 1.25, 1.5, 2] as const;
/** Pages kept rendered around the viewport; the rest keep only their sized slot. */
const RENDER_WINDOW = 2;
/** Documents above this page count render pages strictly on demand (no prefetch). */
const LARGE_DOCUMENT_PAGES = 300;
/** Pages measured per layout publish; bounds setState count while slots stream in. */
const LAYOUT_BATCH = 8;

type PdfDocument = PDFDocumentProxy;

type PageLayout = { width: number; height: number };

/**
 * Read-only PDF viewer on pdf.js. The bytes come through the snapshot's preview grant; pages render
 * to a canvas plus a selectable text layer, only for the pages near the viewport, so a 1000-page
 * file keeps at most a handful of canvases alive. Memory is bounded by the render window, not by
 * the document.
 */
export function PdfViewer(props: DocumentViewerProps) {
  return <PdfViewerSession key={documentPreviewKey(props.snapshot)} {...props} />;
}

function PdfViewerSession({ snapshot, className }: DocumentViewerProps) {
  const { t } = useTranslation();
  const [pdf, setPdf] = useState<PdfDocument | null>(null);
  const [layouts, setLayouts] = useState<PageLayout[]>([]);
  const [pageWidth, setPageWidth] = useState(0);
  const [zoom, setZoom] = useState<number | 'fit'>('fit');
  const { token, finish, status, error } = useDocumentPreviewLoad(snapshot.previewGrant.token);
  const scroller = useRef<HTMLDivElement | null>(null);
  const [rendered, setRendered] = useState<Set<number>>(() => new Set());
  const pageContainers = useRef(new Map<number, HTMLDivElement>());

  useEffect(() => {
    let cancelled = false;
    let loaded: PdfDocument | null = null;
    void (async () => {
      const response = await fetch(workspaceFilePreviewUrl(token), { cache: 'no-store' });
      if (!response.ok) throw new Error(`preview-${response.status}`);
      const data = new Uint8Array(await response.arrayBuffer());
      const task = pdfjs.getDocument({ data });
      loaded = await task.promise;
      if (cancelled) {
        void loaded.destroy();
        return;
      }
      const first = await loaded.getPage(1);
      if (cancelled) return;
      const { width, height } = first.getViewport({ scale: 1 });
      setLayouts(Array.from({ length: loaded.numPages }, () => ({ width, height })));
      setPdf(loaded);
      finish(null);
    })().catch((reason: unknown) => {
      if (cancelled) return;
      const message = String((reason as { name?: string; message?: string } | null)?.name ?? reason ?? '');
      finish(message === 'PasswordException' ? 'workspace-file.document-encrypted' : 'workspace-file.document-render-failed');
    });
    return () => {
      cancelled = true;
      void loaded?.destroy();
      setPdf(null);
      setLayouts([]);
      setRendered(new Set());
    };
  }, [token, finish]);

  // The document becomes ready together with its placeholder slots. Start probing only
  // after that render commits; a zero-delay timer alone does not establish commit order.
  useEffect(() => {
    if (!pdf || pdf.numPages > LARGE_DOCUMENT_PAGES) return;
    let cancelled = false;
    void (async () => {
      for (let start = 2; start <= pdf.numPages; start += LAYOUT_BATCH) {
        const batch: PageLayout[] = [];
        for (let n = start; n < start + LAYOUT_BATCH && n <= pdf.numPages; n++) {
          const page = await pdf.getPage(n);
          if (cancelled) return;
          const { width, height } = page.getViewport({ scale: 1 });
          batch.push({ width, height });
        }
        setLayouts(previous => {
          const next = previous.slice();
          next.splice(start - 1, batch.length, ...batch);
          return next;
        });
        if (start + LAYOUT_BATCH <= pdf.numPages) {
          await new Promise(resolve => setTimeout(resolve, 0));
          if (cancelled) return;
        }
      }
    })().catch(() => { /* failed size probes keep their existing placeholder */ });
    return () => { cancelled = true; };
  }, [pdf]);

  const scale = useMemo(() => {
    if (zoom === 'fit') {
      const first = layouts[0];
      if (!first || pageWidth <= 0) return 1;
      return Math.max(0.25, Math.min(3, (pageWidth - 32) / first.width));
    }
    return zoom;
  }, [zoom, layouts, pageWidth]);

  // Track which slots are visible; render only those (plus a small window) and release the rest.
  useEffect(() => {
    const root = scroller.current;
    if (!pdf || !root || typeof IntersectionObserver === 'undefined') return;
    const visiblePages = new Set<number>();
    const observer = new IntersectionObserver((entries) => {
      for (const entry of entries) {
        const pageNumber = Number((entry.target as HTMLElement).dataset.pageNumber);
        if (Number.isNaN(pageNumber)) continue;
        if (entry.isIntersecting) visiblePages.add(pageNumber);
        else visiblePages.delete(pageNumber);
      }
      const keep = new Set<number>();
      for (const pageNumber of visiblePages) {
        for (let delta = -RENDER_WINDOW; delta <= RENDER_WINDOW; delta += 1) keep.add(pageNumber + delta);
      }
      setRendered((previous) => {
        const next = new Set([...keep].filter((page) => page >= 1 && page <= pdf.numPages));
        return next.size === previous.size && [...next].every((page) => previous.has(page)) ? previous : next;
      });
    }, { root, rootMargin: '200px 0px' });
    for (const element of pageContainers.current.values()) observer.observe(element);
    // All keyed slots commit with the document; canvas/text-layer mutations do not add slots.
    return () => observer.disconnect();
  }, [pdf]);

  return (
    <div className={cn('flex h-full min-h-0 flex-col', className)} data-pdf-viewer="true">
      <div className="flex shrink-0 items-center gap-1 border-b border-border/50 px-2 py-1">
        <PdfPageNavigation count={pdf?.numPages ?? 0} slots={pageContainers} scroller={scroller} />
        <span className="flex-1" />
        <Select value={zoom === 'fit' ? 'fit' : String(zoom)} onValueChange={(value) => setZoom(value === 'fit' ? 'fit' : Number(value))}>
          <SelectTrigger className="h-7 w-28 text-xs" aria-label={t('workspace.filesPanel.pdfZoom')}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="fit">{t('workspace.filesPanel.pdfFitWidth')}</SelectItem>
            {ZOOM_LEVELS.map((level) => <SelectItem key={level} value={String(level)}>{Math.round(level * 100)}%</SelectItem>)}
          </SelectContent>
        </Select>
      </div>
      <div className="relative min-h-0 flex-1">
        <div ref={(element) => {
          scroller.current = element;
          if (element) setPageWidth(element.clientWidth);
        }} className="h-full overflow-auto" data-pdf-scroller="true">
          {status === 'ready' && layouts.length > 0 ? layouts.map((layout, index) => {
            const pageNumber = index + 1;
            return (
              <div
                key={pageNumber}
                data-page-number={pageNumber}
                ref={(element) => { if (element) pageContainers.current.set(pageNumber, element); else pageContainers.current.delete(pageNumber); }}
                className="relative mx-auto my-4 overflow-hidden bg-white shadow-sm"
                style={{ width: layout.width * scale, height: layout.height * scale }}
              >
                {rendered.has(pageNumber) && pdf ? (
                  <PageCanvas pdf={pdf} pageNumber={pageNumber} layout={layout} scale={scale} />
                ) : null}
              </div>
            );
          }) : null}
        </div>
        {status === 'loading' ? (
          <div className="absolute inset-0 flex items-center justify-center bg-background/60" role="status">
            <span className="flex items-center gap-2 text-sm text-muted-foreground"><LoaderCircle className="size-4 animate-spin" />{t('workspace.filesPanel.documentLoading')}</span>
          </div>
        ) : null}
        {status === 'error' ? (
          <p role="alert" className="absolute inset-x-0 bottom-0 m-2 rounded-md border border-destructive/40 bg-popover/95 px-2 py-1 text-xs text-destructive">
            {workspaceFileErrorMessage(t, { code: error })}
          </p>
        ) : null}
      </div>
    </div>
  );
}

/**
 * Canvas + text layer for one rendered page, owned by this mount alone. The effect re-runs when the
 * document, page or scale changes; its cleanup cancels exactly the render task and text layer it
 * started, and the pipeline re-checks that it is still the owner after every await — so a late
 * result of a superseded or unmounted render can never paint into the container that now belongs
 * to another document, scale, or mount.
 */
function PageCanvas({ pdf, pageNumber, layout, scale }: {
  pdf: PdfDocument;
  pageNumber: number;
  layout: PageLayout;
  scale: number;
}) {
  const host = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const container = host.current;
    if (!container) return;
    let alive = true;
    let task: { cancel?: () => void } | null = null;
    let textLayer: { cancel?: () => void } | null = null;
    const cancelOwned = () => { void task?.cancel?.(); textLayer?.cancel?.(); };
    void (async () => {
      const page = await pdf.getPage(pageNumber);
      if (!alive) return;
      const viewport = page.getViewport({ scale });
      const pixelRatio = Math.min(2, window.devicePixelRatio || 1);
      const canvas = document.createElement('canvas');
      canvas.width = Math.floor(viewport.width * pixelRatio);
      canvas.height = Math.floor(viewport.height * pixelRatio);
      canvas.style.width = '100%';
      canvas.style.height = '100%';
      const context = canvas.getContext('2d');
      if (!context || !alive) return;
      const rendered = page.render({ canvas, canvasContext: context, viewport: page.getViewport({ scale: scale * pixelRatio }) });
      task = rendered;
      const textHost = document.createElement('div');
      textHost.className = 'textLayer';
      const layer = new pdfjs.TextLayer({ textContentSource: page.streamTextContent(), container: textHost, viewport });
      textLayer = layer;
      await rendered.promise;
      if (!alive) return;
      await layer.render();
      if (!alive) return;
      container.replaceChildren(canvas, textHost);
    })().catch(() => { /* cancelled or destroyed-document rejections: the new owner renders instead */ });
    return () => { alive = false; cancelOwned(); };
  }, [pdf, pageNumber, scale]);
  return <div ref={host} className="absolute inset-0" style={{ width: layout.width * scale, height: layout.height * scale }} />;
}

const PAGE_TOP_INSET = 12;

function PdfPageNavigation({ count, slots, scroller }: {
  count: number;
  slots: RefObject<Map<number, HTMLDivElement>>;
  scroller: RefObject<HTMLDivElement | null>;
}) {
  const { t } = useTranslation();
  const [currentPage, setCurrentPage] = useState(1);
  const navigationTop = useRef<number | null>(null);
  useEffect(() => {
    const root = scroller.current;
    if (!root || !count) return;
    let frame: number | null = null;
    const onScroll = () => {
      if (frame !== null) return;
      frame = requestAnimationFrame(() => {
        frame = null;
        const top = root.scrollTop;
        // A short page near the end may not align to the top. Keep an explicit navigation
        // until the user actually scrolls away from the (possibly clamped) target position.
        if (top === navigationTop.current) return;
        navigationTop.current = null;
        if (top > 0 && Math.ceil(top + root.clientHeight) >= root.scrollHeight) {
          setCurrentPage(count);
          return;
        }
        let low = 1, high = count;
        while (low < high) {
          const mid = Math.ceil((low + high) / 2);
          const slot = slots.current.get(mid);
          if (!slot) return;
          if (slot.offsetTop <= top + PAGE_TOP_INSET) low = mid;
          else high = mid - 1;
        }
        setCurrentPage(low);
      });
    };
    root.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      root.removeEventListener('scroll', onScroll);
      if (frame !== null) cancelAnimationFrame(frame);
    };
  }, [count, scroller, slots]);
  const goTo = (page: number) => {
    const root = scroller.current;
    const slot = slots.current.get(page);
    if (!slot || !root) return;
    root.scrollTo({ top: slot.offsetTop - PAGE_TOP_INSET, behavior: 'instant' });
    navigationTop.current = root.scrollTop;
    setCurrentPage(page);
  };
  return <>
    <Button size="icon" variant="ghost" className="size-7" aria-label={t('workspace.filesPanel.pdfPreviousPage')} disabled={!count || currentPage <= 1} onClick={() => goTo(currentPage - 1)}>
      <ChevronLeft className="size-4" />
    </Button>
    <span className="min-w-20 text-center text-xs tabular-nums text-muted-foreground" data-pdf-page-indicator="true">
      {count ? `${currentPage} / ${count}` : '– / –'}
    </span>
    <Button size="icon" variant="ghost" className="size-7" aria-label={t('workspace.filesPanel.pdfNextPage')} disabled={currentPage >= count} onClick={() => goTo(currentPage + 1)}>
      <ChevronRight className="size-4" />
    </Button>
  </>;
}

