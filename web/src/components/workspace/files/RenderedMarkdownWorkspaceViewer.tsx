import { Check, Copy } from 'lucide-react';
import { useCallback, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import {
  Markdown,
  MarkdownResourceLinkProvider,
  useMarkdownResourceLinkHandler,
  type MarkdownResourceLinkHandler,
} from '@/components/prompt-kit/markdown';
import { MarkdownLocalImageProvider } from '@/components/prompt-kit/markdown-local-images';
import type { WorkspaceRootRef } from '@/types';
import { MarkdownViewSwitch } from './MarkdownViewSwitch';
import type { MarkdownViewMode } from '@/lib/markdown-view-preference';

interface RenderedMarkdownWorkspaceViewerProps {
  /** Stable document identity; scopes the transient local-image lease set. */
  documentKey: string;
  value: string;
  /** Canonical path of the Markdown file; relative links and images resolve against its directory. */
  documentPath?: string | null;
  /** Workspace root the document belongs to. `null` disables local images (they need a project). */
  root?: WorkspaceRootRef | null;
  viewMode: MarkdownViewMode;
  onViewModeChange: (mode: MarkdownViewMode) => void;
  previewUnavailable?: boolean;
  className?: string;
}

function parentDirectory(canonicalPath: string): string | null {
  const normalized = canonicalPath.replaceAll('\\', '/');
  const cut = normalized.lastIndexOf('/');
  return cut > 0 ? normalized.slice(0, cut) : null;
}

/**
 * Wraps the workspace link handler so local links inside this document resolve relative to the
 * document directory instead of the workspace root (the chat renderer has no document context).
 */
function DocumentRelativeLinks({ documentPath, children }: { documentPath: string | null; children: React.ReactNode }) {
  const outer = useMarkdownResourceLinkHandler();
  const base = documentPath ? parentDirectory(documentPath) : null;
  const handler = useMemo<MarkdownResourceLinkHandler | null>(() => {
    if (!outer) return null;
    if (!base) return outer;
    // Every capability of the outer handler is forwarded so the link context menu (打开方式,
    // 文件管理器, 复制路径, 引用到对话) works the same as in chat; only the base directory differs.
    return {
      openLocalFile: (rawHref) => outer.openLocalFile(rawHref, base),
      openWebUrl: (href) => outer.openWebUrl?.(href),
      resolveLocalFile: outer.resolveLocalFile
        ? (rawHref) => outer.resolveLocalFile!(rawHref, base)
        : undefined,
      revealLocalFile: outer.revealLocalFile
        ? (target) => outer.revealLocalFile!(target)
        : undefined,
      referenceLocalFile: outer.referenceLocalFile
        ? (target) => outer.referenceLocalFile!(target)
        : undefined,
    };
  }, [outer, base]);
  return <MarkdownResourceLinkProvider handler={handler}>{children}</MarkdownResourceLinkProvider>;
}

/** Read-only rendered Markdown through the chat renderer (Streamdown): code blocks, alerts, tables, Mermaid and links match the conversation. */
export function RenderedMarkdownWorkspaceViewer({
  documentKey,
  value,
  documentPath = null,
  root = null,
  viewMode,
  onViewModeChange,
  previewUnavailable = false,
  className,
}: RenderedMarkdownWorkspaceViewerProps) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const copySource = useCallback(async () => {
    await navigator.clipboard.writeText(value);
    setCopied(true);
    if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    copiedTimerRef.current = setTimeout(() => setCopied(false), 1_500);
  }, [value]);

  return (
    <div data-theme-role="editor" className={`relative flex h-full min-h-0 min-w-0 flex-col ${className ?? ''}`} data-markdown-rendered-view="true">
      <div className="absolute right-2 top-2 z-20 flex items-center gap-0.5 rounded-md border border-border/50 bg-background/88 p-0.5 shadow-sm backdrop-blur">
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              size="icon"
              variant="ghost"
              className="size-6"
              data-markdown-copy-source="true"
              onClick={() => void copySource()}
              aria-label={t('workspace.filesPanel.copyMarkdownSource')}
            >
              {copied ? <Check className="size-3 text-emerald-600" /> : <Copy className="size-3" />}
            </Button>
          </TooltipTrigger>
          <TooltipContent>{t(copied ? 'workspace.filesPanel.markdownSourceCopied' : 'workspace.filesPanel.copyMarkdownSource')}</TooltipContent>
        </Tooltip>
        <MarkdownViewSwitch value={viewMode} onChange={onViewModeChange} previewUnavailable={previewUnavailable} />
      </div>
      <div className="min-h-0 flex-1 overflow-auto px-4 py-3 text-[14px]">
        <MarkdownLocalImageProvider scopeKey={documentKey} root={root} documentPath={documentPath}>
          <DocumentRelativeLinks documentPath={documentPath}>
            <Markdown flavor="document" className="text-[14px] leading-6">
              {value}
            </Markdown>
          </DocumentRelativeLinks>
        </MarkdownLocalImageProvider>
      </div>
    </div>
  );
}
