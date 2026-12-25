import { useCallback, useState } from 'react';
import type { WorkspaceRootRef } from '@/types';
import {
  loadMarkdownViewPreference,
  markdownViewFromEditorMode,
  saveMarkdownViewPreference,
  type MarkdownViewMode,
} from '@/lib/markdown-view-preference';
import { fileContentStore } from './file-content-store';
import { RenderedMarkdownWorkspaceViewer } from './RenderedMarkdownWorkspaceViewer';
import { WorkspaceFileEditor } from './WorkspaceFileEditor';

interface ReadonlyMarkdownWorkspaceViewerProps {
  documentKey: string;
  value: string;
  contentRevision?: number;
  onMarkdownLinkClick?: (href: string) => void;
  quoteLabel?: string | null;
  /** File name or canonical path; selects the remembered view preference and anchors relative links/images. */
  documentPath?: string | null;
  /** Workspace root the document belongs to; local images need a project to resolve grants. */
  root?: WorkspaceRootRef | null;
}

const noop = () => undefined;

/**
 * Read-only Markdown: "预览" renders through the chat renderer, "源码" shows the read-only editor.
 * The view preference is remembered per extension, so every Markdown file opens the way the user
 * last left Markdown; documents above the live-preview limit are pinned to source.
 */
function ReadonlyMarkdownWorkspaceViewerSession({
  documentKey,
  value,
  contentRevision = 0,
  onMarkdownLinkClick,
  quoteLabel,
  documentPath = null,
  root = null,
}: ReadonlyMarkdownWorkspaceViewerProps) {
  const [requestedMode, setRequestedMode] = useState<MarkdownViewMode>(() => loadMarkdownViewPreference(documentPath ?? ''));
  const livePreviewAvailable = fileContentStore.canUseMarkdownLivePreview(value.length);
  const viewMode: MarkdownViewMode = livePreviewAvailable ? requestedMode : 'source';
  const changeMode = useCallback((mode: MarkdownViewMode) => {
    setRequestedMode(mode);
    saveMarkdownViewPreference(documentPath ?? '', mode);
  }, [documentPath]);

  if (viewMode === 'preview') {
    return (
      <RenderedMarkdownWorkspaceViewer
        documentKey={documentKey}
        value={value}
        documentPath={documentPath}
        root={root}
        viewMode="preview"
        onViewModeChange={changeMode}
      />
    );
  }

  return (
    <WorkspaceFileEditor
      documentKey={documentKey}
      value={value}
      editable={false}
      language="markdown"
      highlight={fileContentStore.shouldHighlight(value.length)}
      contentRevision={contentRevision}
      target={null}
      targetRevision={0}
      onChange={noop}
      onSave={noop}
      initialStateJson={null}
      onPersistState={noop}
      markdownMode="source"
      markdownLivePreviewAvailable={false}
      markdownRenderedPreviewAvailable={livePreviewAvailable}
      onMarkdownModeChange={(mode) => changeMode(markdownViewFromEditorMode(mode))}
      onMarkdownLinkClick={onMarkdownLinkClick}
      quoteLabel={quoteLabel}
    />
  );
}

export function ReadonlyMarkdownWorkspaceViewer(props: ReadonlyMarkdownWorkspaceViewerProps) {
  return <ReadonlyMarkdownWorkspaceViewerSession key={props.documentKey} {...props} />;
}
