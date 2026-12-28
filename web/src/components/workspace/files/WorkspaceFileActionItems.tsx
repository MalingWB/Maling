import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Copy, CopySlash, FilePlus2, FolderOpen } from 'lucide-react';
import { ContextMenuItem, ContextMenuSeparator } from '@/components/ui/context-menu';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { OpenWithMenuItem, type OpenWithTarget } from './OpenWithMenuItem';

export function copyableAbsolutePath(path: string) {
  if (path.startsWith('\\\\?\\UNC\\')) return `\\\\${path.slice(8)}`;
  return path.startsWith('\\\\?\\') ? path.slice(4) : path;
}

export function copyableRelativePath(path: string) { return path.replaceAll('\\', '/'); }

/**
 * Shared read-only actions in the unified menu order: ① 打开方式 · 在文件管理器中打开 ── ② 引用到对话 ·
 * 复制绝对路径 · 复制相对路径. Resource owners decide capabilities and authorization.
 */
export function WorkspaceFileActionItems({ absolutePath, relativePath, relativeBaseLabel, reveal, reference, openWith, onCopyFailed, trailingOpenItems, copyPaths = true }: {
  absolutePath: string | null;
  relativePath: string | null;
  relativeBaseLabel?: string;
  reveal?: { disabled: boolean; run: () => void };
  reference?: { disabled: boolean; run: () => void };
  openWith?: { target: OpenWithTarget; onError: (code: string) => void; onCustomize?: () => void };
  /** Surface-specific "去别处看" items (terminal here, search in folder) kept in the first group. */
  trailingOpenItems?: React.ReactNode;
  /** Copy-path items are file-only in the unified menu (folders keep ≤ 11 items). */
  copyPaths?: boolean;
  onCopyFailed: () => void;
}) {
  const { t } = useTranslation();
  const copy = (event: Event, value: string) => {
    event.stopPropagation();
    void (async () => {
      if (!navigator.clipboard) throw new Error('clipboard-unavailable');
      await navigator.clipboard.writeText(value);
    })().catch(onCopyFailed);
  };
  const relativeItem = <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" disabled={relativePath === null}
    onSelect={e => relativePath !== null && copy(e, copyableRelativePath(relativePath))}>
    <CopySlash className="size-3.5" />{t('workspace.filesPanel.copyRelativePath')}
  </ContextMenuItem>;
  const hasOpenGroup = Boolean(openWith || reveal || trailingOpenItems);
  const hasUseGroup = Boolean(reference || (copyPaths && (absolutePath !== null || relativePath !== null)));
  return <>
    {openWith && <OpenWithMenuItem target={openWith.target} onError={openWith.onError} onCustomize={openWith.onCustomize} />}
    {reveal && <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" disabled={reveal.disabled}
      onSelect={e => { e.stopPropagation(); reveal.run(); }}>
      <FolderOpen className="size-3.5" />{t('workspace.filesPanel.openInFileManager')}</ContextMenuItem>}
    {trailingOpenItems}
    {hasOpenGroup && hasUseGroup && <ContextMenuSeparator className="my-1" />}
    {reference && <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" disabled={reference.disabled}
      onSelect={e => { e.stopPropagation(); reference.run(); }}>
      <FilePlus2 className="size-3.5" />{t('workspace.filesPanel.referenceToConversation')}
    </ContextMenuItem>}
    {copyPaths ? <>
      <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" disabled={absolutePath === null}
        onSelect={e => absolutePath !== null && copy(e, copyableAbsolutePath(absolutePath))}>
        <Copy className="size-3.5" />{t('workspace.filesPanel.copyAbsolutePath')}
      </ContextMenuItem>
      {relativeBaseLabel ? <Tooltip><TooltipTrigger asChild>{relativeItem}</TooltipTrigger>
        <TooltipContent side="right">{relativeBaseLabel}</TooltipContent></Tooltip> : relativeItem}
    </> : null}
  </>;
}
