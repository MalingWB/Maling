import { LoaderCircle } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { workspaceFilePreviewUrl } from '@/api';
import { cn } from '@/lib/utils';
import { workspaceFileErrorMessage } from '@/lib/workspace-file-errors';
import type { DocumentFileSnapshotVm } from '@/types';
import { renderAsync } from 'docx-preview';

/**
 * Frames the rendered document without scripts: no \`allow-scripts\`, so nothing a document could
 * embed can run. \`allow-same-origin\` is required for the parent to hand docx-preview the frame's
 * DOM; the frame's own CSP additionally blocks every network and script source.
 */
const FRAME_HTML = `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data: blob:; style-src 'unsafe-inline'; font-src data:; connect-src 'none'; script-src 'none'; form-action 'none';"><style>
html, body { margin: 0; background: transparent; }
body { color: #1f2328; }
.docx-wrapper { background: transparent !important; padding: 16px 8px !important; }
.docx-wrapper > section.docx { box-shadow: none !important; margin-bottom: 16px !important; width: min(100%, 8.5in) !important; }
@media (prefers-color-scheme: dark) { body { color: #e6e6e6; } .docx-wrapper > section.docx { background: #1b1b1b !important; } }
</style></head><body></body></html>`;

/**
 * Read-only DOCX rendering through docx-preview inside a sandboxed frame. The package is loaded
 * with the document (both are off the critical path); unmounting the frame releases the DOM and
 * every image the document produced.
 */
export function DocxViewer({ snapshot, className }: { snapshot: DocumentFileSnapshotVm; className?: string }) {
  const { t } = useTranslation();
  const frame = useRef<HTMLIFrameElement | null>(null);
  const [status, setStatus] = useState<'loading' | 'ready' | 'error'>('loading');
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setStatus('loading');
    setError(null);
    const element = frame.current;
    if (!element) return;
    const frameDocument = element.contentDocument;
    if (!frameDocument) {
      setError('workspace-file.document-render-failed');
      setStatus('error');
      return;
    }
    frameDocument.open();
    frameDocument.write(FRAME_HTML);
    frameDocument.close();
    void (async () => {
      const response = await fetch(workspaceFilePreviewUrl(snapshot.previewGrant.token), { cache: 'no-store' });
      if (!response.ok) throw new Error(`preview-${response.status}`);
      const data = await response.arrayBuffer();
      if (cancelled) return;
      await renderAsync(data, frameDocument.body, frameDocument.head, {
        className: 'docx',
        inWrapper: true,
        ignoreLastRenderedPageBreak: true,
        experimental: false,
        useBase64URL: true,
        renderHeaders: false,
        renderFooters: false,
      });
      if (!cancelled) setStatus('ready');
    })().catch((reason: unknown) => {
      if (cancelled) return;
      setError(reason instanceof Error && /encrypt/i.test(reason.message) ? 'workspace-file.document-encrypted' : 'workspace-file.document-render-failed');
      setStatus('error');
    });
    return () => { cancelled = true; };
  }, [snapshot.previewGrant.token]);

  return (
    <div className={cn('relative h-full min-h-0', className)} data-docx-viewer="true">
      <iframe
        ref={frame}
        aria-label={snapshot.name}
        sandbox="allow-same-origin"
        className="h-full w-full border-0 bg-transparent"
        data-docx-frame="true"
      />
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
  );
}
