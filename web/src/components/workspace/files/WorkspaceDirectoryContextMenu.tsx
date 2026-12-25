import { useTranslation } from 'react-i18next';
import { Clipboard, ClipboardPaste, FilePlus, FolderPlus, PencilLine, Scissors, Search, SquareTerminal, Trash2 } from 'lucide-react';
import { ContextMenuItem, ContextMenuSeparator } from '@/components/ui/context-menu';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import type { AddWorkspaceFileRefResult } from '../workspace-file-reference-bridge';
import type { WorkspaceDirectoryEntryVm } from '@/types';
import { WorkspaceFileActionItems } from './WorkspaceFileActionItems';
import type { OpenWithTarget } from './OpenWithMenuItem';
export { copyableAbsolutePath, copyableRelativePath } from './WorkspaceFileActionItems';

interface WorkspaceDirectoryContextMenuProps {
  canonicalPath: string;
  relativePath: string;
  entry?: WorkspaceDirectoryEntryVm;
  canReferenceToConversation?: boolean;
  onCopyFailed: () => void;
  onOpenInFileManager: (relativePath: string) => void;
  onReferenceToConversation?: (entry: WorkspaceDirectoryEntryVm) => AddWorkspaceFileRefResult;
  /** 「打开方式」row (external editors + default app); hidden for read-only sources. */
  openWith?: { target: OpenWithTarget; onError: (code: string) => void; onCustomize?: () => void };
  /** Cut/copy/paste within the workspace; paste targets `relativePath` (a directory). */
  clipboard?: {
    mode: 'cut' | 'copy';
    canPaste: boolean;
    onCut: (entry: WorkspaceDirectoryEntryVm) => void;
    onCopy: (entry: WorkspaceDirectoryEntryVm) => void;
    onPaste: (targetParentRelativePath: string) => void;
  };
  /** "在此目录打开终端" / "在此文件夹中搜索" (directories only). */
  onOpenTerminal?: (relativePath: string) => void;
  onSearchInFolder?: (relativePath: string) => void;
  /** Present only where the entry can be edited in place (the workspace tree). */
  entryActions?: WorkspaceEntryMenuActions;
}

export interface WorkspaceEntryMenuActions {
  onCreate: (entry: WorkspaceDirectoryEntryVm, kind: 'file' | 'directory') => void;
  onRename: (entry: WorkspaceDirectoryEntryVm) => void;
  onDelete: (entry: WorkspaceDirectoryEntryVm) => void;
}

/**
 * Tree-row menu in the unified v1 order: ① 去别处看 → ② 拿去用 → ③ 新建 → ④ 改文件 → ⑤ 删除.
 * File: 打开方式 · 在文件管理器中打开 ── 引用到对话 · 复制路径 · 复制相对路径 ── 剪切 · 复制 · 重命名 ── 删除
 * Folder: 打开方式 · 在文件管理器中打开 · 在此目录打开终端 · 在此文件夹中搜索 ── 新建文件 · 新建文件夹 ── 剪切 · 复制 · 粘贴 · 重命名 ── 删除
 */
export function WorkspaceDirectoryContextMenu({
  canonicalPath,
  relativePath,
  entry,
  canReferenceToConversation = false,
  onCopyFailed,
  onOpenInFileManager,
  onReferenceToConversation,
  openWith,
  clipboard,
  onOpenTerminal,
  onSearchInFolder,
  entryActions,
}: WorkspaceDirectoryContextMenuProps) {
  const readOnly = useReadOnlyExperience();
  const { t } = useTranslation();
  const isDirectory = entry?.kind === 'directory';
  const referenceAction = entry && onReferenceToConversation
    && canReferenceWorkspaceFileToConversation(entry.kind, canReferenceToConversation, readOnly)
    ? { entry, onReferenceToConversation }
    : null;
  const editableEntry = entry && entryActions && !readOnly ? { entry, actions: entryActions } : null;
  const clipboardEntry = clipboard && entry && !readOnly ? { ...clipboard, entry } : null;
  const showCopyPaths = !isDirectory;
  return <>
    <WorkspaceFileActionItems absolutePath={canonicalPath} relativePath={relativePath} onCopyFailed={onCopyFailed}
      copyPaths={showCopyPaths}
      reveal={!readOnly ? { disabled: false, run: () => onOpenInFileManager(relativePath) } : undefined}
      reference={referenceAction ? { disabled: false, run: () => referenceAction.onReferenceToConversation(referenceAction.entry) } : undefined}
      // 「打开方式」opens a file in an editor; folders only offer the actions that make sense for them.
      openWith={!readOnly && openWith && !isDirectory ? openWith : undefined}
      trailingOpenItems={isDirectory && !readOnly && (onOpenTerminal || onSearchInFolder) ? <>
        {onOpenTerminal ? <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={() => onOpenTerminal(relativePath)}>
          <SquareTerminal className="size-3.5" />
          {t('workspace.filesPanel.openTerminalHere')}
        </ContextMenuItem> : null}
        {onSearchInFolder ? <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={() => onSearchInFolder(relativePath)}>
          <Search className="size-3.5" />
          {t('workspace.filesPanel.searchInFolder')}
        </ContextMenuItem> : null}
      </> : undefined} />
    {editableEntry && isDirectory ? <>
      <ContextMenuSeparator className="my-1" />
      <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={() => editableEntry.actions.onCreate(editableEntry.entry, 'file')}>
        <FilePlus className="size-3.5" />
        {t('workspace.filesPanel.newFile')}
      </ContextMenuItem>
      <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={() => editableEntry.actions.onCreate(editableEntry.entry, 'directory')}>
        <FolderPlus className="size-3.5" />
        {t('workspace.filesPanel.newFolder')}
      </ContextMenuItem>
    </> : null}
    {clipboardEntry || editableEntry ? <ContextMenuSeparator className="my-1" /> : null}
    {clipboardEntry ? <>
      <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={() => clipboardEntry.onCut(clipboardEntry.entry)}>
        <Scissors className="size-3.5" />
        {t('workspace.filesPanel.cut')}
      </ContextMenuItem>
      <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={() => clipboardEntry.onCopy(clipboardEntry.entry)}>
        <Clipboard className="size-3.5" />
        {t('workspace.filesPanel.copy')}
      </ContextMenuItem>
      {isDirectory ? (
        <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" disabled={!clipboardEntry.canPaste} onSelect={() => clipboardEntry.onPaste(clipboardEntry.entry.relativePath)}>
          <ClipboardPaste className="size-3.5" />
          {t('workspace.filesPanel.paste')}
        </ContextMenuItem>
      ) : null}
    </> : null}
    {editableEntry ? (
      <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={() => editableEntry.actions.onRename(editableEntry.entry)}>
        <PencilLine className="size-3.5" />
        {t('workspace.filesPanel.rename')}
      </ContextMenuItem>
    ) : null}
    {editableEntry ? <>
      <ContextMenuSeparator className="my-1" />
      <ContextMenuItem variant="destructive" className="h-8 gap-2 px-2 py-1 text-xs" onSelect={() => editableEntry.actions.onDelete(editableEntry.entry)}>
        <Trash2 className="size-3.5" />
        {t('workspace.filesPanel.delete')}
      </ContextMenuItem>
    </> : null}
  </>;
}

/** Items for the tree's blank-area menu: paste into the root when something can be pasted. */
export function WorkspaceRootPasteItems({ canPaste, onPaste }: { canPaste: boolean; onPaste: () => void }) {
  const { t } = useTranslation();
  return (
    <>
      <ContextMenuSeparator className="my-1" />
      <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" disabled={!canPaste} onSelect={onPaste}>
        <ClipboardPaste className="size-3.5" />
        {t('workspace.filesPanel.paste')}
      </ContextMenuItem>
    </>
  );
}

export function canReferenceWorkspaceFileToConversation(
  kind: string | undefined,
  hasComposerCommand: boolean,
  readOnly: boolean,
) {
  return !readOnly && kind === 'file' && hasComposerCommand;
}
