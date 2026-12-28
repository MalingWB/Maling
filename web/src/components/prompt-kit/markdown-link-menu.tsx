import { Copy, CopySlash, FilePlus2 } from 'lucide-react';
import { useEffect, useRef, useState, type ReactElement } from 'react';
import { useTranslation } from 'react-i18next';
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuSeparator, ContextMenuTrigger } from '@/components/ui/context-menu';
import { Popover, PopoverAnchor, PopoverContent } from '@/components/ui/popover';
import { OpenWithMenuItem, type OpenWithTarget } from '@/components/workspace/files/OpenWithMenuItem';
import { copyableAbsolutePath, copyableRelativePath } from '@/components/workspace/files/WorkspaceFileActionItems';
import { displayAppError } from '@/i18n';
import { workspaceFileErrorMessage } from '@/lib/workspace-file-errors';
import type { MarkdownLocalFileTarget, MarkdownResourceLinkHandler } from './markdown';

/** 1-based position parsed from the link (`:line[:col]` or `#Lline`). */
export interface MarkdownLinkPosition {
  line: number;
  column: number | null;
}

type Resolution =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | { kind: 'ready'; target: MarkdownLocalFileTarget }
  | { kind: 'error'; message: string };

/** `path:line[:col]` suffix for copied paths; empty without a line. */
export function pathPositionSuffix(line: number | null, column: number | null): string {
  if (line === null) return '';
  return column !== null && column > 1 ? `:${line}:${column}` : `:${line}`;
}

interface MarkdownResourceLinkMenuProps {
  localHref: string;
  position: MarkdownLinkPosition | null;
  handler: MarkdownResourceLinkHandler;
  onOpen: () => void;
  children: ReactElement;
}

/**
 * Context menu of a local file link in rendered Markdown (chat): 打开 · 打开方式 · 在文件管理器中打开 ──
 * 复制绝对路径 · 复制相对路径（带行号） ── 引用到对话. The canonical target is resolved through the
 * link handler when the menu opens, so opening the menu never reads the file up front. Handlers
 * that cannot resolve links (read-only demo surfaces) only get 打开.
 */
export function MarkdownResourceLinkMenu({ localHref, position, handler, onOpen, children }: MarkdownResourceLinkMenuProps) {
  const { t } = useTranslation();
  const [resolution, setResolution] = useState<Resolution>({ kind: 'idle' });
  const [failure, setFailure] = useState<string | null>(null);
  const request = useRef(0);
  useEffect(() => () => { request.current += 1; }, []);

  const openChanged = (open: boolean) => {
    if (!open) return;
    const revision = ++request.current;
    setFailure(null);
    if (!handler.resolveLocalFile) return;
    setResolution({ kind: 'loading' });
    void handler.resolveLocalFile(localHref).then((result) => {
      if (revision !== request.current) return;
      setResolution(result.status === 'resolved'
        ? { kind: 'ready', target: result.target }
        : { kind: 'error', message: displayAppError(t, result.error) });
    }, (error: unknown) => {
      if (revision === request.current) setResolution({ kind: 'error', message: displayAppError(t, error) });
    });
  };

  // Without a resolving handler (read-only demo surfaces) the link only opens.
  const resolvable = Boolean(handler.resolveLocalFile);
  const target = resolution.kind === 'ready' ? resolution.target : null;
  const line = position?.line ?? target?.line ?? null;
  const column = position?.column ?? target?.column ?? null;
  const openWithTarget: OpenWithTarget | null = target ? {
    projectId: target.projectId,
    workspacePath: target.workspacePath,
    canonicalPath: target.canonicalPath,
    externalAccessToken: target.externalAccessToken,
    line,
    column,
  } : null;
  const relativeWithPosition = target?.relativePath
    ? `${copyableRelativePath(target.relativePath)}${pathPositionSuffix(line, column)}`
    : null;
  const copy = async (value: string | null) => {
    if (value === null) return;
    try {
      if (!navigator.clipboard) throw new Error('clipboard-unavailable');
      await navigator.clipboard.writeText(value);
    } catch {
      setFailure(t('workspace.filesPanel.pathCopyFailed'));
    }
  };
  const report = (promise: Promise<void> | undefined) => {
    if (!promise) return;
    void promise.catch((error: unknown) => setFailure(displayAppError(t, error)));
  };

  return (
    <Popover open={failure !== null} onOpenChange={(open) => { if (!open) setFailure(null); }}>
      <ContextMenu onOpenChange={openChanged}>
        <PopoverAnchor asChild><ContextMenuTrigger asChild>{children}</ContextMenuTrigger></PopoverAnchor>
        <ContextMenuContent className="min-w-48" data-markdown-file-link-menu="true">
          <ContextMenuItem onSelect={(event) => { event.stopPropagation(); onOpen(); }}>{t('common.open')}</ContextMenuItem>
          {resolvable ? (
            <>
              {openWithTarget ? (
                <OpenWithMenuItem
                  target={openWithTarget}
                  onError={(code) => setFailure(workspaceFileErrorMessage(t, { code }))}
                />
              ) : null}
              <ContextMenuItem
                disabled={!target?.relativePath || !handler.revealLocalFile}
                onSelect={(event) => { event.stopPropagation(); if (target) report(handler.revealLocalFile?.(target)); }}
              >
                {t('workspace.filesPanel.openInFileManager')}
              </ContextMenuItem>
              <ContextMenuSeparator className="my-1" />
              <ContextMenuItem className="gap-2" disabled={!target} onSelect={(event) => { event.stopPropagation(); void copy(target ? copyableAbsolutePath(target.canonicalPath) : null); }}>
                <Copy className="size-3.5" />{t('workspace.filesPanel.copyAbsolutePath')}
              </ContextMenuItem>
              <ContextMenuItem className="gap-2" disabled={!relativeWithPosition} onSelect={(event) => { event.stopPropagation(); void copy(relativeWithPosition); }}>
                <CopySlash className="size-3.5" />{position ? t('workspace.filesPanel.copyRelativePathWithLine') : t('workspace.filesPanel.copyRelativePath')}
              </ContextMenuItem>
              {handler.referenceLocalFile ? (
                <ContextMenuItem className="gap-2" disabled={!target?.relativePath}
                  onSelect={(event) => { event.stopPropagation(); if (target) report(handler.referenceLocalFile?.(target)); }}>
                  <FilePlus2 className="size-3.5" />
                  {t('workspace.filesPanel.referenceToConversation')}
                </ContextMenuItem>
              ) : null}
              {resolution.kind === 'loading' || resolution.kind === 'error' ? (
                <p role="status" className="max-w-64 px-2 py-1 text-xs text-muted-foreground">
                  {resolution.kind === 'loading' ? t('workspace.filesPanel.loadingFile') : resolution.message}
                </p>
              ) : null}
            </>
          ) : null}
        </ContextMenuContent>
      </ContextMenu>
      <PopoverContent className="max-w-72 p-2 text-xs" role="alert" side="bottom"
        onOpenAutoFocus={(event) => event.preventDefault()} onCloseAutoFocus={(event) => event.preventDefault()}>
        <span className="text-destructive">{failure}</span>
      </PopoverContent>
    </Popover>
  );
}
