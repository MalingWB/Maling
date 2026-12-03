import { useEffect, useMemo, useState, type Ref } from 'react';
import { useTranslation } from 'react-i18next';
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from '@/components/ui/context-menu';
import CodeMirror, { basicSetup, type ReactCodeMirrorRef } from '@uiw/react-codemirror';
import { EditorState, type Extension } from '@codemirror/state';
import { EditorView, lineNumbers } from '@codemirror/view';
import { getChunks, unifiedMergeView } from '@codemirror/merge';
import { diffClipboardSelection, unifiedDiffSelection } from '@/lib/diff-chunk-selection';
import type { FileComparisonVm, GitFileComparisonVm } from '@/types';
import {
  loadWorkspaceLanguageForPath,
  workspaceEditorTheme,
  workspaceSyntaxHighlighting,
} from './editor-extensions';
import { DiffSelectionQuote, type DiffQuoteSourceBase } from './EditorSelectionQuote';

export const DIFF_VIEW_SCAN_LIMIT = 10_000;
export const DIFF_VIEW_TIMEOUT_MS = 300;

type ReadonlyComparisonVm = Pick<FileComparisonVm | GitFileComparisonVm, 'path' | 'before' | 'after'>;

export function ReadonlyUnifiedDiff({
  comparison,
  editorRef,
  ariaLabel,
  onCreateEditor,
  onChunksChange,
  quoteSource = null,
}: {
  comparison: ReadonlyComparisonVm;
  editorRef?: Ref<ReactCodeMirrorRef>;
  ariaLabel: string;
  onCreateEditor?: (view: EditorView) => void;
  onChunksChange?: (count: number) => void;
  /** Where selection quotes come from; without it the diff offers no quoting. */
  quoteSource?: DiffQuoteSourceBase | null;
}) {
  const { t } = useTranslation();
  const [copySelection, setCopySelection] = useState<ReturnType<typeof diffClipboardSelection>>(null);
  const [copyFailed, setCopyFailed] = useState(false);
  const [language, setLanguage] = useState<Extension | null>(null);
  const [view, setView] = useState<EditorView | null>(null);

  useEffect(() => {
    let cancelled = false;
    void loadWorkspaceLanguageForPath(comparison.path).then((extension) => {
      if (!cancelled) setLanguage(extension);
    });
    return () => { cancelled = true; };
  }, [comparison.path]);

  const before = comparison.before?.content ?? '';
  const after = comparison.after?.content ?? '';
  const extensions = useMemo(() => {
    const next: Extension[] = [
      basicSetup({ lineNumbers: false, foldGutter: false, drawSelection: false }),
      lineNumbers(),
      EditorState.readOnly.of(true),
      EditorView.editable.of(false),
      EditorView.contentAttributes.of({ tabindex: '0' }),
      EditorView.lineWrapping,
      workspaceEditorTheme,
      workspaceSyntaxHighlighting,
      unifiedDiffSelection,
    ];
    if (language) next.push(language);
    next.push(unifiedMergeView({
      original: before,
      highlightChanges: true,
      gutter: true,
      mergeControls: false,
      collapseUnchanged: { margin: 3, minSize: 8 },
      diffConfig: { scanLimit: DIFF_VIEW_SCAN_LIMIT, timeout: DIFF_VIEW_TIMEOUT_MS },
    }));
    return next;
  }, [before, language]);

  const copy = async (text: string | null | undefined) => {
    if (text == null) return;
    try { await navigator.clipboard.writeText(text); }
    catch { setCopyFailed(true); }
  };

  return (
    <ContextMenu onOpenChange={open => {
      if (open) {
        setCopyFailed(false);
        setCopySelection(view && diffClipboardSelection(view));
      } else setCopySelection(null);
    }}>
      <ContextMenuTrigger asChild>
        <div className="relative h-full min-h-0">
          <CodeMirror
            ref={editorRef}
            value={after}
            height="100%"
            width="100%"
            theme="none"
            basicSetup={false}
            editable={false}
            extensions={extensions}
            onCreateEditor={(created) => {
              setView(created);
              onCreateEditor?.(created);
            }}
            onUpdate={(update) => {
              const changed = update.docChanged || update.transactions.some((transaction) => transaction.reconfigured);
              if (!onChunksChange || !changed) return;
              onChunksChange(getChunks(update.state)?.chunks.length ?? 0);
            }}
            className="h-full min-h-0 min-w-0 max-w-full overflow-hidden [&_.cm-editor]:h-full [&_.cm-editor]:max-w-full [&_.cm-scroller]:max-w-full [&_.cm-scroller]:overflow-y-auto [&_.cm-scroller]:overflow-x-hidden"
            aria-label={ariaLabel}
          />
          <DiffSelectionQuote view={view} source={quoteSource} />
          {copyFailed && <p role="alert" className="absolute bottom-2 left-2 rounded bg-background px-2 py-1 text-xs text-destructive">{t('turnFiles.copySelectionFailed')}</p>}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem disabled={!copySelection} onSelect={() => void copy(copySelection?.preferred)}>
          {t('turnFiles.copySelection')}
        </ContextMenuItem>
        <ContextMenuItem disabled={!copySelection} onSelect={() => void copy(copySelection?.original)}>
          {t('turnFiles.copySelectedOriginal')}
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}
