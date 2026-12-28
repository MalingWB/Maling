import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import CodeMirror, { basicSetup, type ReactCodeMirrorRef } from '@uiw/react-codemirror';
import { historyField } from '@codemirror/commands';
import { foldGutter } from '@codemirror/language';
import { highlightSelectionMatches } from '@codemirror/search';
import { Compartment, EditorSelection, EditorState, Prec, type Extension } from '@codemirror/state';
import {
  EditorView,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers,
} from '@codemirror/view';
import { Check, Copy, CopySlash, Globe, LoaderCircle } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { isDocumentAnchorHref } from '@/lib/file-link';
import { MARKDOWN_ALERT_TYPES, markdownAlertTitleKey, type MarkdownAlertType } from '@/lib/markdown-alerts';
import { DEFAULT_HTML_VIEW_MODE, loadMarkdownViewPreference, markdownEditorModeFromView, markdownViewFromEditorMode, saveMarkdownViewPreference, type MarkdownViewMode } from '@/lib/markdown-view-preference';
import { useRemoteImageTrust } from '@/lib/remote-image-trust-store';
import { isRemoteImageSource, remoteImageHost } from '@/lib/remote-image-trust';
import type { FileTargetLocationVm } from '@/types';
import type { MarkdownEditorMode, MarkdownImageState } from './file-content-store';
import { registerFileHandoffReader } from './file-handoff';
import {
  loadMarkdownLanguageExtension,
  loadMarkdownPreviewExtensions,
} from './markdown-live-preview';
import {
  markdownImagePreview,
  type MarkdownImagePreviewConfig,
  predecodeMarkdownImagesNearViewport,
  updateMarkdownImagePreview,
} from './markdown-image-preview';
import {
  captureMarkdownTableRowViewport,
  markdownTableRangeAt,
  markdownTableRowAnchorFromSource,
  markdownTableRowScreenPoint,
  type MarkdownTableRowViewportAnchor,
} from './markdown-table-viewport';
import '@atomic-editor/editor/styles.css';
import { EditorSelectionQuote } from './EditorSelectionQuote';
import { workspaceFilePreviewUrl } from '@/api';
import { HtmlSandboxPreview } from './HtmlSandboxPreview';
import { MarkdownViewMenu, MarkdownViewSwitch, type RichViewOption } from './MarkdownViewSwitch';
import { RICH_MARKDOWN_MAX_BYTES, utf8ByteLength } from './rich-markdown/limits';

// Tiptap and the Markdown codec are only needed once a file enters 编辑 mode.
const RichMarkdownEditor = lazy(() => import('./RichMarkdownEditor').then((module) => ({ default: module.RichMarkdownEditor })));
import { OpenWithMenuItem, type OpenWithTarget } from './OpenWithMenuItem';
import { copyableAbsolutePath, copyableRelativePath } from './WorkspaceFileActionItems';
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuSeparator, ContextMenuTrigger } from '@/components/ui/context-menu';
import {
  loadWorkspaceLanguage,
  workspaceEditorTheme,
  workspaceStructureExtensions,
  workspaceSyntaxHighlighting,
} from './editor-extensions';

interface WorkspaceFileEditorProps {
  documentKey: string;
  value: string;
  editable: boolean;
  language: string | null;
  highlight: boolean;
  contentRevision: number;
  target: FileTargetLocationVm | null;
  targetRevision: number;
  onChange: (value: string) => void;
  onSave: () => void;
  initialStateJson: unknown | null;
  captureFileHandoff?: boolean;
  initialViewportAnchor?: EditorViewportAnchor | null;
  initialViewportScrollTop?: number;
  initialConsumedLocationRevision?: number;
  onConsumeLocationTarget?: (revision: number) => void;
  onPersistState: (state: unknown, viewportAnchor?: EditorViewportAnchor | null, scrollTop?: number) => void;
  /** Reports the 1-based line of the primary cursor after selection or document changes (for "打开方式" 定位). */
  onCursorChange?: (line: number) => void;
  onLocationAdjusted?: (adjusted: boolean) => void;
  markdownMode?: MarkdownEditorMode | null;
  markdownLivePreviewAvailable?: boolean;
  /** The parent renders "preview" itself (read-only rendered view), so the option stays enabled. */
  markdownRenderedPreviewAvailable?: boolean;
  onMarkdownModeChange?: (mode: MarkdownEditorMode) => void;
  /** Whether the rich (编辑) editor is mounted, so the host can keep local image grants alive for it. */
  onRichEditingChange?: (editing: boolean) => void;
  markdownImages?: ReadonlyMap<string, MarkdownImageState>;
  markdownHasTableImages?: boolean;
  onMarkdownImagePreviewError?: (rawSrc: string, failedToken: string) => void;
  onMarkdownLinkClick?: (href: string) => void;
  onOpenInBrowser?: () => void | Promise<void>;
  /** Names the file in quotes taken from a selection; without it the editor offers no quoting. */
  quoteLabel?: string | null;
  /** Enables the line-number gutter menu (copy path with line, open elsewhere at this line). */
  lineActions?: {
    absolutePath: string;
    relativePath: string | null;
    openWith: OpenWithTarget;
    onError: (code: string) => void;
    onCopyFailed: () => void;
  };
}

/** Visible middle state while the rich editor chunk downloads (≤ 100 ms rule). */
function ViewerSkeleton() {
  return (
    <div className="flex h-full items-center justify-center text-sm text-muted-foreground" role="status" aria-label="rich-markdown-loading">
      <LoaderCircle className="size-4 animate-spin" />
    </div>
  );
}

export interface EditorViewportAnchor {
  position: number;
  blockOffsetTop: number;
  blockRange: { from: number; to: number };
  widgetRange: { from: number; to: number } | null;
  widgetAnchor: MarkdownTableRowViewportAnchor | null;
}

interface PendingMarkdownModeTransition {
  mode: MarkdownEditorMode;
  viewport: EditorViewportAnchor;
  targetRevisionAtCapture: number;
}

interface MarkdownPreviewProfile {
  revision: number;
  extensions: Extension[];
}

type MarkdownImagePreviewProfile = Required<MarkdownImagePreviewConfig>;

const EMPTY_MARKDOWN_IMAGES = new Map<string, MarkdownImageState>();
const VIEWPORT_ANCHOR_INSET_PX = 1;

function sameMarkdownImagePreviewProfile(
  left: MarkdownImagePreviewProfile | null,
  right: MarkdownImagePreviewProfile,
) {
  return left?.images === right.images
    && left.trustedImageHosts === right.trustedImageHosts
    && left.alertTitles === right.alertTitles
    && left.onPreviewError === right.onPreviewError
    && left.onLinkClick === right.onLinkClick;
}

export function captureEditorViewportAnchor(view: EditorView): EditorViewportAnchor {
  const viewportTop = Math.max(0, view.scrollDOM.getBoundingClientRect().top - view.documentTop);
  const block = view.elementAtHeight(viewportTop + VIEWPORT_ANCHOR_INSET_PX);
  const widgetRange = block.widget && block.to > block.from
    ? { from: block.from, to: block.to }
    : null;
  const tableRow = widgetRange
    ? captureMarkdownTableRowViewport(
      view,
      widgetRange,
      view.scrollDOM.getBoundingClientRect().top + VIEWPORT_ANCHOR_INSET_PX,
    )
    : null;
  const blockProgress = widgetRange && block.height > 0
    ? Math.min(1, Math.max(0, (viewportTop - block.top) / block.height))
    : 0;
  const position = tableRow?.position ?? (widgetRange
    ? Math.min(
      widgetRange.to - 1,
      widgetRange.from + Math.floor((widgetRange.to - widgetRange.from) * blockProgress),
    )
    : block.from);
  return {
    position: Math.min(view.state.doc.length, Math.max(0, position)),
    blockOffsetTop: widgetRange ? 0 : block.top - viewportTop,
    blockRange: { from: block.from, to: block.to },
    widgetRange,
    widgetAnchor: tableRow?.anchor ?? null,
  };
}

export function retainWidgetViewportAnchor(
  view: EditorView,
  captured: EditorViewportAnchor,
  remembered: EditorViewportAnchor | null,
) {
  if (captured.widgetRange) return captured;
  if (
    remembered?.widgetRange
    && remembered.position >= captured.blockRange.from
    && remembered.position <= captured.blockRange.to
  ) return remembered;
  const tableRange = remembered?.widgetRange
    && captured.position >= remembered.widgetRange.from
    && captured.position < remembered.widgetRange.to
    ? remembered.widgetRange
    : markdownTableRangeAt(view.state, captured.position);
  if (!tableRange) return captured;
  const lineBlock = view.lineBlockAt(captured.position);
  const rowProgress = lineBlock.height > 0
    ? Math.min(1, Math.max(0, -captured.blockOffsetTop / lineBlock.height))
    : 0;
  const tableRow = markdownTableRowAnchorFromSource(
    view.state.doc,
    tableRange,
    captured.position,
    rowProgress,
  );
  return {
    ...captured,
    position: tableRow.position,
    blockOffsetTop: 0,
    widgetRange: tableRange,
    widgetAnchor: tableRow.anchor,
  };
}

export function restoreEditorViewportAnchor(view: EditorView, anchor: EditorViewportAnchor) {
  view.dispatch({
    effects: editorViewportScrollEffect(view, anchor),
  });
}

export function editorViewportScrollEffect(view: EditorView, anchor: EditorViewportAnchor) {
  const position = Math.min(view.state.doc.length, Math.max(0, anchor.position));
  return EditorView.scrollIntoView(position, {
    y: 'start',
    yMargin: Math.max(0, anchor.blockOffsetTop),
  });
}

function editorWidgetBlockAt(view: EditorView, position: number) {
  const lineBlock = view.lineBlockAt(position);
  if (lineBlock.widget) return lineBlock;
  return Array.isArray(lineBlock.type)
    ? lineBlock.type.find((part) => part.widget && part.from <= position && part.to >= position) ?? null
    : null;
}

export function scrollEditorViewportAnchor(view: EditorView, anchor: EditorViewportAnchor) {
  const position = Math.min(view.state.doc.length, Math.max(0, anchor.position));
  if (anchor.widgetRange && anchor.widgetAnchor) {
    const screenPoint = markdownTableRowScreenPoint(
      view,
      anchor.widgetRange,
      anchor.widgetAnchor,
    );
    if (screenPoint !== null) {
      const scrollerTop = view.scrollDOM.getBoundingClientRect().top;
      const nextScrollTop = view.scrollDOM.scrollTop
        + (screenPoint - anchor.blockOffsetTop - scrollerTop) / view.scaleY;
      view.scrollDOM.scrollTop = Math.min(
        Math.max(0, view.scrollDOM.scrollHeight - view.scrollDOM.clientHeight),
        Math.max(0, nextScrollTop),
      );
      return;
    }
  }
  const lineBlock = view.lineBlockAt(position);
  const visibleWidget = view.viewportLineBlocks.flatMap((candidate) => (
    Array.isArray(candidate.type) ? candidate.type : [candidate]
  )).find((candidate) => candidate.widget && candidate.from <= position && candidate.to >= position);
  const block = visibleWidget ?? (
    Array.isArray(lineBlock.type)
      ? lineBlock.type.find((part) => part.widget && part.from <= position && part.to >= position) ?? lineBlock
      : lineBlock
  );
  const widgetProgress = block.widget && block.to > block.from
    ? Math.min(1, Math.max(0, (position - block.from) / (block.to - block.from)))
    : 0;
  const targetPoint = block.widget
    ? block.top + block.height * widgetProgress
    : block.top;
  const viewportTop = Math.max(0, view.scrollDOM.getBoundingClientRect().top - view.documentTop);
  const nextScrollTop = view.scrollDOM.scrollTop
    + (targetPoint - anchor.blockOffsetTop - viewportTop) / view.scaleY;
  view.scrollDOM.scrollTop = Math.min(
    Math.max(0, view.scrollDOM.scrollHeight - view.scrollDOM.clientHeight),
    Math.max(0, nextScrollTop),
  );
}

export function normalizeCodeMirrorValue(value: string) {
  return value.replace(/\r\n?/gu, '\n');
}

function targetSelection(view: EditorView, target: FileTargetLocationVm) {
  const lineNumber = Math.min(Math.max(1, target.line ?? 1), view.state.doc.lines);
  const line = view.state.doc.line(lineNumber);
  const columnOffset = Math.min(Math.max(0, (target.column ?? 1) - 1), line.length);
  const anchor = line.from + columnOffset;
  const head = target.endLine && target.endLine >= lineNumber
    ? view.state.doc.line(Math.min(target.endLine, view.state.doc.lines)).to
    : anchor;
  return {
    selection: EditorSelection.single(anchor, head),
    anchor,
    adjusted: target.line !== lineNumber
      || (target.column != null && target.column - 1 !== columnOffset)
      || (target.endLine != null && target.endLine > view.state.doc.lines),
  };
}

export function WorkspaceFileEditor({
  documentKey,
  value,
  editable,
  language,
  highlight,
  contentRevision,
  target,
  targetRevision,
  onChange,
  onSave,
  initialStateJson,
  captureFileHandoff = false,
  initialViewportAnchor = null,
  initialViewportScrollTop = 0,
  initialConsumedLocationRevision = 0,
  onConsumeLocationTarget,
  onPersistState,
  onCursorChange,
  onLocationAdjusted,
  markdownMode = null,
  markdownLivePreviewAvailable = true,
  markdownRenderedPreviewAvailable = false,
  onMarkdownModeChange,
  onRichEditingChange,
  markdownImages = EMPTY_MARKDOWN_IMAGES,
  markdownHasTableImages = false,
  onMarkdownImagePreviewError,
  onMarkdownLinkClick,
  onOpenInBrowser,
  quoteLabel = null,
  lineActions,
}: WorkspaceFileEditorProps) {
  const { t } = useTranslation();
  const editorRef = useRef<ReactCodeMirrorRef>(null);
  const liveViewRef = useRef<EditorView | null>(null);
  const onSaveRef = useRef(onSave);
  const cursorChangeRef = useRef(onCursorChange);
  const lastCursorLineRef = useRef<number | null>(null);
  const onChangeRef = useRef(onChange);
  const onMarkdownLinkClickRef = useRef(onMarkdownLinkClick);
  const onMarkdownImagePreviewErrorRef = useRef(onMarkdownImagePreviewError);
  const onLocationAdjustedRef = useRef(onLocationAdjusted);
  const onPersistStateRef = useRef(onPersistState);
  const onConsumeLocationTargetRef = useRef(onConsumeLocationTarget);
  const readingAnchorRef = useRef<EditorViewportAnchor | null>(initialViewportAnchor);
  const readingScrollTopRef = useRef(Math.max(0, initialViewportScrollTop));
  const initialScrollTopRef = useRef(Math.max(0, initialViewportScrollTop));
  const pendingRestoreScrollRef = useRef(initialViewportScrollTop > 0);
  const ignoreReadingCaptureRef = useRef(initialViewportAnchor != null || initialViewportScrollTop > 0);
  const sessionViewportPendingRef = useRef(initialViewportAnchor != null);
  const valueRef = useRef(value);
  const targetRevisionRef = useRef(targetRevision);
  const markdownImagesRef = useRef(markdownImages);
  const pendingModeTransitionRef = useRef<PendingMarkdownModeTransition | null>(null);
  const pendingViewportRestoreRef = useRef<EditorViewportAnchor | null>(null);
  const pendingViewportMeasureFrameRef = useRef<{ id: number; win: Window } | null>(null);
  const restoredModeAnchorRef = useRef<{ mode: MarkdownEditorMode; anchor: EditorViewportAnchor } | null>(null);
  const modeTransitionRequestRef = useRef(0);
  const appliedTargetRevisionsRef = useRef(new Map<string, number>());
  if (initialConsumedLocationRevision > (appliedTargetRevisionsRef.current.get(documentKey) ?? 0)) {
    appliedTargetRevisionsRef.current.set(documentKey, initialConsumedLocationRevision);
  }
  const locationTargetPending = Boolean(
    target?.line
    && targetRevision > (appliedTargetRevisionsRef.current.get(documentKey) ?? 0),
  );
  if (locationTargetPending && sessionViewportPendingRef.current) {
    sessionViewportPendingRef.current = false;
    ignoreReadingCaptureRef.current = false;
  }
  const appliedModeProfileRef = useRef<string | null>(null);
  const initialModeProfileRef = useRef<string | null>(null);
  const appliedLanguageProfileRef = useRef<string | null>(null);
  const initialLanguageProfileRef = useRef<string | null>(null);
  const appliedEditorPolicyProfileRef = useRef<string | null>(null);
  const initialEditorPolicyProfileRef = useRef<string | null>(null);
  const appliedMarkdownImagePreviewProfileRef = useRef<MarkdownImagePreviewProfile | null>(null);
  const initialMarkdownImagePreviewProfileRef = useRef<MarkdownImagePreviewProfile | null>(null);
  const editorExtensionsRef = useRef<Extension[] | null>(null);
  const targetIntentRef = useRef({ documentKey, target, targetRevision });
  const languageCompartment = useMemo(() => new Compartment(), []);
  const modeCompartment = useMemo(() => new Compartment(), []);
  const editorPolicyCompartment = useMemo(() => new Compartment(), []);
  const [languageExtension, setLanguageExtension] = useState<Extension | null>(null);
  const [languageExtensionRevision, setLanguageExtensionRevision] = useState(0);
  const [markdownLanguageExtension, setMarkdownLanguageExtension] = useState<Extension | null>(null);
  const [markdownLanguageRevision, setMarkdownLanguageRevision] = useState(0);
  const [markdownPreviewProfile, setMarkdownPreviewProfile] = useState<MarkdownPreviewProfile | null>(null);
  const [activeEditorView, setActiveEditorView] = useState<EditorView | null>(null);
  useEffect(() => {
    if (!captureFileHandoff || !activeEditorView) return;
    return registerFileHandoffReader(documentKey, () => ({
      selection: activeEditorView.state.selection.toJSON(),
      viewport: captureEditorViewportAnchor(activeEditorView),
      scrollTop: activeEditorView.scrollDOM.scrollTop,
    }));
  }, [activeEditorView, captureFileHandoff, documentKey]);
  const [modeTransitionPending, setModeTransitionPending] = useState(false);
  const [previewExtensionsFailed, setPreviewExtensionsFailed] = useState(false);
  const [previewLoadAttempt, setPreviewLoadAttempt] = useState(0);
  const [copied, setCopied] = useState(false);
  // HTML documents share the Markdown 预览｜源码 switch; "preview" renders the current text in a
  // sandboxed frame. The choice is remembered per extension like the Markdown one.
  const [htmlView, setHtmlView] = useState<MarkdownViewMode>(() => loadMarkdownViewPreference(quoteLabel ?? '', undefined, DEFAULT_HTML_VIEW_MODE));
  // 编辑 (rich) mode for editable Markdown only. One admission rule governs every entry: the host
  // is writable, the document is within the size limit, and the *current* content has passed the
  // lossless round-trip check. Until the check decides, the document stays on 预览/源码 — a
  // remembered preference alone never mounts an editor that could re-serialize lossily.
  const richAdmission = Boolean(markdownMode) && editable;
  type RichSource = { documentKey: string; contentRevision: number; value: string };
  const source = useMemo(() => ({ documentKey, contentRevision, value }), [documentKey, contentRevision, value]);
  const sourceRef = useRef(source);
  sourceRef.current = source;
  // A remembered preference requests admission once per load, not once per keystroke.
  const openingSource = useMemo(() => sourceRef.current, [documentKey, contentRevision, richAdmission]);
  const preferredRich = useMemo(() => loadMarkdownViewPreference(quoteLabel ?? '') === 'rich', [documentKey, quoteLabel]);
  const [richChoice, setRichChoice] = useState<{ documentKey: string; request: RichSource | null } | null>(null);
  const request = richChoice?.documentKey === documentKey
    ? (richChoice.request && (richChoice.request.contentRevision === contentRevision ? richChoice.request : openingSource))
    : preferredRich ? openingSource : null;
  const [checkedRich, setCheckedRich] = useState<{ source: RichSource; option: RichViewOption } | null>(null);
  const lastRichEdit = useRef<RichSource | null>(null);
  const ownRichEdit = lastRichEdit.current?.documentKey === documentKey && lastRichEdit.current.contentRevision === contentRevision && lastRichEdit.current.value === value;
  // A source edit needs only the constant-time lower bound. Admission measures exact UTF-8
  // bytes on demand; the active rich editor still enforces the ceiling on its own output.
  const sizeAllowed = value.length <= RICH_MARKDOWN_MAX_BYTES && (!ownRichEdit
    || value.length <= RICH_MARKDOWN_MAX_BYTES / 3 || utf8ByteLength(value) <= RICH_MARKDOWN_MAX_BYTES);
  const verdict = checkedRich?.source === source ? checkedRich.option : null;
  // An unchecked document may request a check with the button, but never mount the editor.
  const richOption: RichViewOption = !richAdmission ? 'hidden' : !sizeAllowed ? 'unavailable-size'
    : verdict ?? (request === source && !ownRichEdit ? 'pending-check' : 'available');
  const richEditing = richAdmission && sizeAllowed && request !== null && (ownRichEdit || (request === source && verdict === 'available'));
  useEffect(() => {
    if (!richEditing) lastRichEdit.current = null;
    onRichEditingChange?.(richEditing);
    return () => { if (richEditing) onRichEditingChange?.(false); };
  }, [onRichEditingChange, richEditing]);
  // Line-number gutter menu: the line under the pointer is captured when the menu opens.
  const [gutterMenuOpen, setGutterMenuOpen] = useState(false);
  const [gutterLine, setGutterLine] = useState<number | null>(null);
  const onGutterContextMenu = (event: React.MouseEvent<HTMLDivElement>) => {
    const target = event.target as HTMLElement | null;
    const view = editorRef.current?.view;
    const position = view?.posAtCoords({ x: event.clientX, y: event.clientY }) ?? null;
    // Preventing default here tells the Radix trigger not to open for content-area right clicks.
    if (!lineActions || !view || position === null || !target?.closest('.cm-gutters')) {
      event.preventDefault();
      return;
    }
    setGutterLine(view.state.doc.lineAt(position).number);
  };
  const copyLinePath = async (event: Event, value: string | null) => {
    event.stopPropagation();
    if (value === null) return;
    void (async () => {
      if (!navigator.clipboard) throw new Error('clipboard-unavailable');
      await navigator.clipboard.writeText(value);
    })().catch(lineActions?.onCopyFailed);
  };
  const [openingInBrowser, setOpeningInBrowser] = useState(false);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const cancelPendingViewportMeasure = useCallback(() => {
    const pendingFrame = pendingViewportMeasureFrameRef.current;
    if (pendingFrame) pendingFrame.win.cancelAnimationFrame(pendingFrame.id);
    pendingViewportMeasureFrameRef.current = null;
  }, []);
  onSaveRef.current = onSave;
  cursorChangeRef.current = onCursorChange;
  onChangeRef.current = onChange;
  onMarkdownLinkClickRef.current = onMarkdownLinkClick;
  onMarkdownImagePreviewErrorRef.current = onMarkdownImagePreviewError;
  onLocationAdjustedRef.current = onLocationAdjusted;
  onPersistStateRef.current = onPersistState;
  onConsumeLocationTargetRef.current = onConsumeLocationTarget;
  markdownImagesRef.current = markdownImages;
  const editorValue = useMemo(() => normalizeCodeMirrorValue(value), [value]);
  valueRef.current = editorValue;
  targetRevisionRef.current = targetRevision;
  targetIntentRef.current = { documentKey, target, targetRevision };
  const routeMarkdownLink = useCallback((href: string) => {
    if (isDocumentAnchorHref(href)) {
      if (href.trim() === '#') editorRef.current?.view?.scrollDOM.scrollTo({ left: 0, top: 0 });
      return;
    }
    onMarkdownLinkClickRef.current?.(href);
  }, []);
  const routeMarkdownImagePreviewError = useCallback((rawSrc: string, failedToken: string) => {
    onMarkdownImagePreviewErrorRef.current?.(rawSrc, failedToken);
  }, []);
  const remoteImageTrust = useRemoteImageTrust();
  const trustedImageHosts = useMemo(() => new Set(remoteImageTrust.trustedHosts), [remoteImageTrust]);
  const alertTitles = useMemo(() => Object.fromEntries(
    MARKDOWN_ALERT_TYPES.map((type) => [type, t(markdownAlertTitleKey(type))]),
  ) as Record<MarkdownAlertType, string>, [t]);
  const markdownImagePreviewProfile = useMemo<MarkdownImagePreviewProfile>(() => ({
    images: markdownImages,
    trustedImageHosts,
    alertTitles,
    onPreviewError: routeMarkdownImagePreviewError,
    onLinkClick: routeMarkdownLink,
  }), [alertTitles, markdownImages, routeMarkdownImagePreviewError, routeMarkdownLink, trustedImageHosts]);

  useEffect(() => {
    let active = true;
    if (markdownMode !== null && markdownLivePreviewAvailable) {
      setLanguageExtension(null);
      return () => { active = false; };
    }
    if (!highlight) {
      setLanguageExtension(null);
      setLanguageExtensionRevision((revision) => revision + 1);
      return () => { active = false; };
    }
    void loadWorkspaceLanguage(language).then((extension) => {
      if (active) {
        setLanguageExtension(extension);
        setLanguageExtensionRevision((revision) => revision + 1);
      }
    });
    return () => { active = false; };
  }, [highlight, language, markdownLivePreviewAvailable, markdownMode]);

  useEffect(() => {
    let active = true;
    if (markdownMode === null || !markdownLivePreviewAvailable) {
      setMarkdownLanguageExtension(null);
      return () => { active = false; };
    }
    setPreviewExtensionsFailed(false);
    void loadMarkdownLanguageExtension().then((extension) => {
      if (active) {
        setMarkdownLanguageExtension(extension);
        setMarkdownLanguageRevision((revision) => revision + 1);
      }
    }).catch(() => {
      if (active) setPreviewExtensionsFailed(true);
    });
    return () => { active = false; };
  }, [markdownLivePreviewAvailable, markdownMode === null, previewLoadAttempt]);

  useEffect(() => {
    let active = true;
    if (markdownMode === null || !markdownLivePreviewAvailable) {
      setMarkdownPreviewProfile(null);
      return () => { active = false; };
    }
    setPreviewExtensionsFailed(false);
    void loadMarkdownPreviewExtensions(routeMarkdownLink, !markdownHasTableImages).then((extensions) => {
      if (active) {
        setMarkdownPreviewProfile((current) => ({
          revision: (current?.revision ?? 0) + 1,
          extensions,
        }));
      }
    }).catch(() => {
      if (active) setPreviewExtensionsFailed(true);
    });
    return () => { active = false; };
  }, [markdownHasTableImages, markdownLivePreviewAvailable, markdownMode === null, previewLoadAttempt, routeMarkdownLink]);

  const previewMode = markdownMode === 'live-preview' && markdownLivePreviewAvailable;
  const desiredEditorMode: MarkdownEditorMode = previewMode && markdownPreviewProfile && !previewExtensionsFailed ? 'live-preview' : 'source';
  const stableMarkdownLanguage = markdownMode !== null && markdownLivePreviewAvailable;
  const editorReady = editorExtensionsRef.current !== null
    || previewExtensionsFailed
    || !stableMarkdownLanguage
    || (markdownLanguageExtension !== null && (!previewMode || markdownPreviewProfile !== null));
  const baseEditorExtensions = useMemo<Extension[]>(() => [
    ...basicSetup({
      lineNumbers: false,
      highlightActiveLineGutter: false,
      foldGutter: false,
      highlightActiveLine: false,
      highlightSelectionMatches: false,
      searchKeymap: true,
    }),
    workspaceEditorTheme,
    workspaceSyntaxHighlighting,
    workspaceStructureExtensions,
    // Cursor line for "打开方式" positioning; read through a ref so the extension identity is stable.
    EditorView.updateListener.of((update) => {
      if (!update.selectionSet && !update.docChanged) return;
      const line = update.state.doc.lineAt(update.state.selection.main.head).number;
      if (line === lastCursorLineRef.current) return;
      lastCursorLineRef.current = line;
      cursorChangeRef.current?.(line);
    }),
    EditorView.lineWrapping,
    EditorView.scrollHandler.of((view, range, options) => {
      const anchor = pendingViewportRestoreRef.current;
      if (!anchor) return false;
      const position = Math.min(view.state.doc.length, Math.max(0, anchor.position));
      if (range.head !== position || options.y !== 'start') return false;
      if (anchor.widgetAnchor && !editorWidgetBlockAt(view, position)) {
        pendingViewportRestoreRef.current = null;
        ignoreReadingCaptureRef.current = false;
        return false;
      }
      pendingViewportRestoreRef.current = null;
      ignoreReadingCaptureRef.current = false;
      scrollEditorViewportAnchor(view, anchor);
      readingAnchorRef.current = anchor;
      return true;
    }),
    EditorView.domEventHandlers({
      scroll(event, view) {
        if (ignoreReadingCaptureRef.current) return false;
        const scroller = view.scrollDOM;
        if (scroller.clientHeight < 1) return false;
        const scrollTop = scroller.scrollTop;
        // Hiding the panel can emit an untrusted scroll that snaps back to the start.
        if (scrollTop <= 1 && readingScrollTopRef.current > 24 && !event.isTrusted) return false;
        pendingRestoreScrollRef.current = false;
        readingScrollTopRef.current = scrollTop;
        try {
          const anchor = captureEditorViewportAnchor(view);
          if (!(anchor.position === 0 && scrollTop > 24)) readingAnchorRef.current = anchor;
        } catch {
          // Geometry is not ready yet. The scroller offset still stands.
        }
        return false;
      },
    }),
    Prec.highest(keymap.of([{ key: 'Mod-s', preventDefault: true, run: () => { onSaveRef.current(); return true; } }])),
  ], []);
  const documentLanguageExtensions = useMemo<Extension[]>(() => {
    if (stableMarkdownLanguage) {
      return markdownLanguageExtension ? [markdownLanguageExtension] : [];
    }
    return languageExtension ? [languageExtension] : [];
  }, [languageExtension, markdownLanguageExtension, stableMarkdownLanguage]);
  const sourceModeExtensions = useMemo<Extension[]>(() => [
    lineNumbers(),
    highlightActiveLineGutter(),
    highlightActiveLine(),
    ...(highlight ? [foldGutter(), highlightSelectionMatches()] : []),
  ], [highlight]);
  const languageProfileSignature = stableMarkdownLanguage
    ? `markdown:${markdownLanguageRevision}`
    : `language:${languageExtensionRevision}`;
  const editorPolicyProfileSignature = editable ? 'editable' : 'read-only';
  const modeProfileSignature = desiredEditorMode === 'live-preview'
    ? `live-preview:${markdownPreviewProfile?.revision ?? 0}:${highlight ? 1 : 0}`
    : `source:${highlight ? 1 : 0}`;
  const currentModeExtensions = useCallback((): Extension[] => {
    if (desiredEditorMode === 'live-preview' && markdownPreviewProfile) {
      return [
        ...markdownPreviewProfile.extensions,
        markdownImagePreview(markdownImagePreviewProfile),
        ...(highlight ? [highlightSelectionMatches()] : []),
      ];
    }
    return sourceModeExtensions;
  }, [desiredEditorMode, highlight, markdownImagePreviewProfile, markdownPreviewProfile, sourceModeExtensions]);
  if (editorReady && !editorExtensionsRef.current) {
    editorExtensionsRef.current = [
      ...baseEditorExtensions,
      languageCompartment.of(documentLanguageExtensions),
      editorPolicyCompartment.of([
        EditorState.readOnly.of(!editable),
        EditorView.editable.of(editable),
      ]),
      modeCompartment.of(currentModeExtensions()),
    ];
    initialLanguageProfileRef.current = languageProfileSignature;
    initialEditorPolicyProfileRef.current = editorPolicyProfileSignature;
    initialMarkdownImagePreviewProfileRef.current = desiredEditorMode === 'live-preview'
      ? markdownImagePreviewProfile
      : null;
    initialModeProfileRef.current = modeProfileSignature;
  }
  const handleChange = useCallback((nextValue: string) => {
    if (nextValue !== valueRef.current) {
      pendingViewportRestoreRef.current = null;
      cancelPendingViewportMeasure();
      restoredModeAnchorRef.current = null;
      onChangeRef.current(nextValue);
    }
  }, [cancelPendingViewportMeasure]);

  const applyPendingTarget = useCallback((view: EditorView) => {
    const intent = targetIntentRef.current;
    const appliedTargetRevision = appliedTargetRevisionsRef.current.get(intent.documentKey) ?? 0;
    if (
      !intent.target?.line
      || intent.targetRevision <= appliedTargetRevision
    ) return false;
    pendingViewportRestoreRef.current = null;
    cancelPendingViewportMeasure();
    const resolved = targetSelection(view, intent.target);
    view.dispatch({
      selection: resolved.selection,
      effects: EditorView.scrollIntoView(resolved.selection.main, { y: 'center' }),
    });
    appliedTargetRevisionsRef.current.set(intent.documentKey, intent.targetRevision);
    onConsumeLocationTargetRef.current?.(intent.targetRevision);
    onLocationAdjustedRef.current?.(resolved.adjusted);
    view.focus();
    return true;
  }, [cancelPendingViewportMeasure]);

  const restoreReadingPosition = useCallback((view: EditorView) => {
    const scrollTop = readingScrollTopRef.current;
    const sessionAnchor = sessionViewportPendingRef.current ? readingAnchorRef.current : null;
    if (scrollTop <= 0 && !sessionAnchor) return;
    const intent = targetIntentRef.current;
    const locationStillPending = Boolean(
      intent.target?.line
      && intent.targetRevision > (appliedTargetRevisionsRef.current.get(intent.documentKey) ?? 0),
    );
    if (locationStillPending) return;
    sessionViewportPendingRef.current = false;
    ignoreReadingCaptureRef.current = true;
    cancelPendingViewportMeasure();
    let attempts = 0;
    const apply = () => {
      if (liveViewRef.current !== view) return;
      if (scrollTop > 0) {
        const max = Math.max(0, view.scrollDOM.scrollHeight - view.scrollDOM.clientHeight);
        // Preview widgets can finish measuring after the editor is created.
        if (max + 8 < scrollTop && attempts < 4) {
          attempts += 1;
          view.requestMeasure({ read: (measured) => measured.scrollDOM.scrollHeight, write: () => apply() });
          return;
        }
        view.scrollDOM.scrollTop = Math.min(scrollTop, max);
        if (view.scrollDOM.scrollTop > 1) pendingRestoreScrollRef.current = false;
      } else if (sessionAnchor) {
        pendingViewportRestoreRef.current = sessionAnchor;
        view.dispatch({ effects: editorViewportScrollEffect(view, sessionAnchor) });
      }
      const viewWindow = view.dom.ownerDocument.defaultView;
      const settle = () => {
        if (liveViewRef.current !== view) return;
        if (scrollTop > 24 && view.scrollDOM.scrollTop <= 1) {
          const max = Math.max(0, view.scrollDOM.scrollHeight - view.scrollDOM.clientHeight);
          if (max + 8 >= scrollTop) view.scrollDOM.scrollTop = Math.min(scrollTop, max);
        }
        ignoreReadingCaptureRef.current = false;
      };
      if (viewWindow) {
        const id = viewWindow.requestAnimationFrame(() => {
          pendingViewportMeasureFrameRef.current = null;
          settle();
        });
        pendingViewportMeasureFrameRef.current = { id, win: viewWindow };
      } else {
        settle();
      }
    };
    view.requestMeasure({ read: (measured) => measured.scrollDOM.scrollHeight, write: () => apply() });
  }, [cancelPendingViewportMeasure]);

  useEffect(() => {
    const view = activeEditorView;
    if (
      !view
      || editorRef.current?.view !== view
      || appliedEditorPolicyProfileRef.current === editorPolicyProfileSignature
    ) return;
    view.dispatch({
      effects: editorPolicyCompartment.reconfigure([
        EditorState.readOnly.of(!editable),
        EditorView.editable.of(editable),
      ]),
    });
    appliedEditorPolicyProfileRef.current = editorPolicyProfileSignature;
  }, [
    activeEditorView,
    editable,
    editorPolicyCompartment,
    editorPolicyProfileSignature,
  ]);

  useEffect(() => {
    const view = activeEditorView;
    if (
      !view
      || editorRef.current?.view !== view
      || appliedLanguageProfileRef.current === languageProfileSignature
    ) return;
    view.dispatch({ effects: languageCompartment.reconfigure(documentLanguageExtensions) });
    appliedLanguageProfileRef.current = languageProfileSignature;
  }, [
    activeEditorView,
    documentLanguageExtensions,
    languageCompartment,
    languageProfileSignature,
  ]);

  useEffect(() => {
    const view = activeEditorView ?? editorRef.current?.view ?? null;
    if (!view || appliedModeProfileRef.current === modeProfileSignature) return;
    const pendingTransition = pendingModeTransitionRef.current;
    let viewport: ReturnType<typeof captureEditorViewportAnchor> | null = null;
    if (pendingTransition?.mode === desiredEditorMode) viewport = pendingTransition.viewport;
    else {
      try {
        viewport = captureEditorViewportAnchor(view);
      } catch {
        viewport = null;
      }
    }
    const hasNewerTarget = Boolean(
      pendingTransition
      && target?.line
      && targetRevision > pendingTransition.targetRevisionAtCapture,
    );
    if (!hasNewerTarget && viewport) {
      cancelPendingViewportMeasure();
      pendingViewportRestoreRef.current = viewport;
    }
    view.dispatch({
      effects: [
        modeCompartment.reconfigure(currentModeExtensions()),
        ...(!hasNewerTarget && viewport ? [editorViewportScrollEffect(view, viewport)] : []),
      ],
    });
    if (!hasNewerTarget && viewport) {
      const viewWindow = view.dom.ownerDocument.defaultView;
      if (viewWindow) {
        const id = viewWindow.requestAnimationFrame(() => {
          pendingViewportMeasureFrameRef.current = null;
          if (
            pendingViewportRestoreRef.current === viewport
            && editorRef.current?.view === view
          ) view.requestMeasure();
        });
        pendingViewportMeasureFrameRef.current = { id, win: viewWindow };
      } else {
        view.requestMeasure();
      }
      restoredModeAnchorRef.current = { mode: desiredEditorMode, anchor: viewport };
    }
    appliedMarkdownImagePreviewProfileRef.current = desiredEditorMode === 'live-preview'
      ? markdownImagePreviewProfile
      : null;
    appliedModeProfileRef.current = modeProfileSignature;
    if (pendingTransition?.mode === desiredEditorMode) {
      pendingModeTransitionRef.current = null;
      setModeTransitionPending(false);
    }
  }, [
    activeEditorView,
    cancelPendingViewportMeasure,
    currentModeExtensions,
    desiredEditorMode,
    markdownImagePreviewProfile,
    modeCompartment,
    modeProfileSignature,
    target?.line,
    targetRevision,
  ]);

  useEffect(() => {
    if (desiredEditorMode !== 'live-preview') return;
    const view = activeEditorView;
    if (
      view
      && editorRef.current?.view === view
      && !sameMarkdownImagePreviewProfile(
        appliedMarkdownImagePreviewProfileRef.current,
        markdownImagePreviewProfile,
      )
    ) {
      updateMarkdownImagePreview(view, markdownImagePreviewProfile);
      appliedMarkdownImagePreviewProfileRef.current = markdownImagePreviewProfile;
    }
  }, [
    activeEditorView,
    desiredEditorMode,
    markdownImagePreviewProfile,
    modeProfileSignature,
  ]);

  useEffect(() => {
    if (!target?.line) return;
    if (activeEditorView && editorRef.current?.view === activeEditorView) applyPendingTarget(activeEditorView);
  }, [activeEditorView, applyPendingTarget, contentRevision, documentKey, modeProfileSignature, target, targetRevision]);

  useEffect(() => () => {
    modeTransitionRequestRef.current += 1;
    cancelPendingViewportMeasure();
    if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    const view = liveViewRef.current ?? editorRef.current?.view ?? null;
    if (view) {
      try {
        const scrollTop = pendingRestoreScrollRef.current ? initialScrollTopRef.current : readingScrollTopRef.current;
        onPersistStateRef.current(view.state.toJSON({ history: historyField }), readingAnchorRef.current, scrollTop);
      } catch {
        const scrollTop = pendingRestoreScrollRef.current ? initialScrollTopRef.current : readingScrollTopRef.current;
        onPersistStateRef.current(undefined, readingAnchorRef.current, scrollTop);
      }
    }
    liveViewRef.current = null;
  }, [cancelPendingViewportMeasure]);

  const copySource = async () => {
    const source = editorRef.current?.view?.state.doc.toString() ?? value;
    await navigator.clipboard.writeText(source);
    setCopied(true);
    if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    copiedTimerRef.current = setTimeout(() => setCopied(false), 1_500);
  };

  const switchMarkdownMode = async (requested: MarkdownEditorMode) => {
    if (!markdownMode || !onMarkdownModeChange || modeTransitionPending) return;
    const nextMode = requested;
    const view = editorRef.current?.view ?? activeEditorView;
    if (!view || (nextMode === 'live-preview' && !markdownPreviewProfile)) {
      onMarkdownModeChange(nextMode);
      if (nextMode === 'live-preview' && previewExtensionsFailed) setPreviewLoadAttempt((attempt) => attempt + 1);
      return;
    }
    const request = modeTransitionRequestRef.current + 1;
    modeTransitionRequestRef.current = request;
    setModeTransitionPending(true);
    if (nextMode === 'live-preview') {
      await predecodeMarkdownImagesNearViewport(view, markdownImagesRef.current);
      if (modeTransitionRequestRef.current !== request) return;
    }
    const capturedViewport = captureEditorViewportAnchor(view);
    const rememberedViewport = restoredModeAnchorRef.current?.mode === (previewMode ? 'live-preview' : 'source')
      ? restoredModeAnchorRef.current.anchor
      : null;
    const retainedViewport = retainWidgetViewportAnchor(view, capturedViewport, rememberedViewport);
    pendingModeTransitionRef.current = {
      mode: nextMode,
      viewport: retainedViewport,
      targetRevisionAtCapture: targetRevisionRef.current,
    };
    onMarkdownModeChange(nextMode);
  };

  const openInBrowser = async () => {
    if (!onOpenInBrowser || openingInBrowser) return;
    setOpeningInBrowser(true);
    try {
      await onOpenInBrowser();
    } finally {
      setOpeningInBrowser(false);
    }
  };

  const showMarkdownCopy = Boolean(markdownMode);
  const canSwitchMarkdownMode = Boolean(markdownMode && onMarkdownModeChange);
  const canSwitchHtmlPreview = Boolean(onOpenInBrowser) && !markdownMode;
  const htmlPreviewVisible = canSwitchHtmlPreview && htmlView === 'preview';
  // Store the verdict with the exact source it describes. A new source cannot enter Tiptap
  // during the render before this effect runs; input serialized by the active editor needn't be reparsed.
  useEffect(() => {
    if (!richAdmission || !sizeAllowed || ownRichEdit || request !== source || verdict !== null) return;
    let cancelled = false;
    const check = async () => {
      const { richMarkdownEligibility } = await import('./rich-markdown/round-trip');
      if (cancelled || request !== sourceRef.current) return;
      const result = richMarkdownEligibility(request.value);
      setCheckedRich({ source: request, option: result.eligible ? 'available' : result.reason === 'size' ? 'unavailable-size' : 'unavailable-lossless' });
      if (result.eligible && richChoice?.request === request) saveMarkdownViewPreference(quoteLabel ?? '', 'rich');
    };
    const run = () => { void check(); };
    if (window.requestIdleCallback) {
      // A busy foreground editor may never become idle; an explicit entry request must finish.
      const handle = window.requestIdleCallback(run, { timeout: 200 });
      return () => { cancelled = true; window.cancelIdleCallback(handle); };
    }
    const handle = window.setTimeout(run, 200);
    return () => { cancelled = true; window.clearTimeout(handle); };
  }, [richAdmission, sizeAllowed, ownRichEdit, request, source, verdict, richChoice, quoteLabel]);
  const activateRichEditing = () => {
    if (richOption !== 'available') return;
    setRichChoice({ documentKey, request: source });
    if (verdict === 'available') saveMarkdownViewPreference(quoteLabel ?? '', 'rich');
  };
  const leaveRichEditing = (mode: 'preview' | 'source') => {
    lastRichEdit.current = null;
    setRichChoice({ documentKey, request: null });
    saveMarkdownViewPreference(quoteLabel ?? '', mode);
    const editorMode = markdownEditorModeFromView(mode);
    // A mode transition only completes when the mode actually changes; returning to the mode the
    // CodeMirror host already has just re-measures it (it was display:none while editing richly).
    if (editorMode === desiredEditorMode) liveViewRef.current?.requestMeasure();
    else void switchMarkdownMode(editorMode);
  };
  // One resolver for the rich editor's pictures: local images load through their preview grant,
  // remote images only when the host is trusted (the same two permissions the CodeMirror live
  // preview enforces). Anything else renders as a placeholder — never as a raw `<img src>`.
  const resolveRichImageSrc = useCallback((src: string) => {
    if (isRemoteImageSource(src)) {
      const host = remoteImageHost(src);
      return host && trustedImageHosts.has(host) ? src : null;
    }
    const image = markdownImages.get(src);
    return image && image.kind === 'ready' ? workspaceFilePreviewUrl(image.previewGrant.token) : null;
  }, [markdownImages, trustedImageHosts]);
  const switchHtmlView = (mode: MarkdownViewMode) => {
    setHtmlView(mode);
    saveMarkdownViewPreference(quoteLabel ?? '', mode);
    // The editor was display:none while previewing; CodeMirror re-measures on demand.
    if (mode === 'source') liveViewRef.current?.requestMeasure();
  };
  const showEditorOverlay = showMarkdownCopy || Boolean(onOpenInBrowser);

  // Host controls: the copy button is shared; source / preview modes show the segmented switch in a
  // floating header, while the rich editor shows a compact mode menu inside its toolbar row (the
  // three-segment control would leave no room for tools on a narrow panel).
  const copySourceButton = showMarkdownCopy ? (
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
  ) : null;
  const editorHeaderItems = (
    <>
        {copySourceButton}
        {canSwitchMarkdownMode ? (
        <MarkdownViewSwitch
          value={richEditing ? 'rich' : markdownViewFromEditorMode(desiredEditorMode)}
          onChange={(mode) => {
            if (mode === 'rich') void activateRichEditing();
            else if (richEditing) leaveRichEditing(mode);
            else {
              setRichChoice({ documentKey, request: null });
              void switchMarkdownMode(markdownEditorModeFromView(mode));
            }
          }}
          rich={richOption}
          previewUnavailable={!markdownLivePreviewAvailable && !markdownRenderedPreviewAvailable}
          pending={modeTransitionPending}
        />
        ) : null}
        {canSwitchHtmlPreview ? (
        <MarkdownViewSwitch value={htmlView} onChange={switchHtmlView} />
        ) : null}
        {onOpenInBrowser ? (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                size="icon"
                variant="ghost"
                className="size-6"
                data-html-open-in-browser="true"
                disabled={openingInBrowser}
                aria-busy={openingInBrowser}
                onClick={() => void openInBrowser()}
                aria-label={t('workspace.filesPanel.openHtmlInBrowser')}
              >
                {openingInBrowser
                  ? <LoaderCircle className="size-3 animate-spin" />
                  : <Globe className="size-3" />}
              </Button>
            </TooltipTrigger>
            <TooltipContent>{t('workspace.filesPanel.openHtmlInBrowser')}</TooltipContent>
          </Tooltip>
        ) : null}
    </>
  );
  const richHeaderItems = (
    <>
      {copySourceButton}
      <MarkdownViewMenu value="rich" pending={modeTransitionPending} onChange={(mode) => { if (mode === 'preview' || mode === 'source') leaveRichEditing(mode); }} />
    </>
  );
  return (
    <div data-theme-role="editor" className="relative h-full min-h-0 min-w-0 w-full">
      {showEditorOverlay && !richEditing ? (
        <div className="absolute right-2 top-2 z-20 flex items-center gap-0.5 rounded-md border border-border/50 bg-background/88 p-0.5 shadow-sm backdrop-blur">
          {editorHeaderItems}
        </div>
      ) : null}
      {editorReady ? (
      <>
      <ContextMenu open={gutterMenuOpen} onOpenChange={setGutterMenuOpen}>
        <ContextMenuTrigger asChild>
      <div className={htmlPreviewVisible || richEditing ? 'hidden' : 'h-full min-h-0'} onContextMenu={onGutterContextMenu} data-editor-host="true">
      <CodeMirror
        ref={editorRef}
        value={editorValue}
        height="100%"
        theme="none"
        basicSetup={false}
        extensions={editorExtensionsRef.current ?? []}
        initialState={initialStateJson ? { json: initialStateJson, fields: { history: historyField } } : undefined}
        onCreateEditor={(view) => {
          appliedLanguageProfileRef.current = initialLanguageProfileRef.current;
          appliedEditorPolicyProfileRef.current = initialEditorPolicyProfileRef.current;
          appliedMarkdownImagePreviewProfileRef.current = initialMarkdownImagePreviewProfileRef.current;
          appliedModeProfileRef.current = initialModeProfileRef.current;
          liveViewRef.current = view;
          restoreReadingPosition(view);
          setActiveEditorView(view);
        }}
        onChange={handleChange}
        onBlur={() => onSaveRef.current()}
        className={desiredEditorMode === 'live-preview'
          ? 'atomic-cm-editor workspace-markdown-live-preview h-full min-h-0 overflow-hidden [&_.cm-editor]:h-full [&_.cm-scroller]:overflow-auto'
          : 'h-full min-h-0 overflow-hidden [&_.cm-editor]:h-full [&_.cm-scroller]:overflow-auto'}
        aria-label="workspace-file-editor"
      />
      </div>
        </ContextMenuTrigger>
        <ContextMenuContent className="min-w-48" data-gutter-line-menu="true">
          {lineActions && gutterLine !== null ? (
            <>
              <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs"
                onSelect={(event) => void copyLinePath(event, `${copyableAbsolutePath(lineActions.absolutePath)}:${gutterLine}`)}>
                <Copy className="size-3.5" />{t('workspace.filesPanel.copyPathWithLine')}
              </ContextMenuItem>
              <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" disabled={lineActions.relativePath === null}
                onSelect={(event) => void copyLinePath(event, lineActions.relativePath === null ? null : `${copyableRelativePath(lineActions.relativePath)}:${gutterLine}`)}>
                <CopySlash className="size-3.5" />{t('workspace.filesPanel.copyRelativePathWithLine')}
              </ContextMenuItem>
              <ContextMenuSeparator className="my-1" />
              <OpenWithMenuItem target={{ ...lineActions.openWith, line: gutterLine, column: null }} onError={lineActions.onError} />
            </>
          ) : null}
        </ContextMenuContent>
      </ContextMenu>
      {htmlPreviewVisible ? <HtmlSandboxPreview value={editorValue} title={quoteLabel ?? ''} /> : null}
      {richEditing ? (
        <Suspense fallback={<ViewerSkeleton />}>
          <RichMarkdownEditor value={editorValue} onChange={(next) => {
            lastRichEdit.current = { documentKey, contentRevision, value: next };
            handleChange(next);
          }} onSave={() => onSaveRef.current()} resolveImageSrc={resolveRichImageSrc} trailing={richHeaderItems} aria-label="workspace-file-editor" />
        </Suspense>
      ) : null}
      </>
      ) : (
        <div className="flex h-full items-center justify-center text-sm text-muted-foreground" aria-label="workspace-markdown-loading">…</div>
      )}
      <EditorSelectionQuote view={activeEditorView} label={quoteLabel} />
    </div>
  );
}
