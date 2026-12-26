import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { EditorContent, useEditor, type Editor } from '@tiptap/react';
import { BubbleMenu } from '@tiptap/react/menus';
import { isTextSelection } from '@tiptap/core';
import { useTranslation } from 'react-i18next';
import { Bold, Code, Italic, Link2, Strikethrough, Unlink } from 'lucide-react';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';
import { richMarkdownExtensions } from './rich-markdown/extensions';
import { decodeNbspEntity, finishMarkdown } from './rich-markdown/round-trip';
import { RichMarkdownToolbar } from './rich-markdown/RichMarkdownToolbar';
import { RichImageResolutionProvider } from './rich-markdown/RichImageNodeView';
import './rich-markdown/rich-markdown.css';

interface RichMarkdownEditorProps {
  /** Markdown from the document store; applied only when it is not this editor's own output. */
  value: string;
  onChange: (markdown: string) => void;
  onSave: () => void;
  resolveImageSrc?: (src: string) => string | null;
  /** Receives the editor once mounted (the host focuses it) and `null` when it is destroyed. */
  onReady?: (editor: Editor | null) => void;
  /** Host controls shown at the end of the toolbar row (view switch, copy source), so they count as used width. */
  trailing?: ReactNode;
  'aria-label': string;
}

/**
 * WYSIWYG Markdown editing on Tiptap: the document stays Markdown (parsed and serialized by
 * `@tiptap/markdown`); formatting is applied with the keyboard shortcuts and the toolbar or the
 * selection menu rather than by typing syntax. Only lossless documents reach this editor (see
 * `markdownRoundTrips`); everything else keeps the source editor.
 */
export function RichMarkdownEditor({ value, onChange, onSave, resolveImageSrc, onReady, trailing, 'aria-label': ariaLabel }: RichMarkdownEditorProps) {
  const resolveImageSrcRef = useRef(resolveImageSrc);
  resolveImageSrcRef.current = resolveImageSrc;
  const resolveForSerializer = useCallback((raw: string) => resolveImageSrcRef.current?.(raw) ?? null, []);
  const extensions = useMemo(() => richMarkdownExtensions({ resolveImageSrc: resolveForSerializer }), [resolveForSerializer]);
  const lastEmittedRef = useRef<string | null>(null);
  const valueRef = useRef(value);
  const onChangeRef = useRef(onChange);
  const onSaveRef = useRef(onSave);
  const onReadyRef = useRef(onReady);
  valueRef.current = value;
  onChangeRef.current = onChange;
  onSaveRef.current = onSave;
  onReadyRef.current = onReady;
  const editor = useEditor({
    extensions,
    content: decodeNbspEntity(value),
    contentType: 'markdown',
    onCreate: ({ editor: instance }) => onReadyRef.current?.(instance),
    onDestroy: () => onReadyRef.current?.(null),
    editorProps: { attributes: { class: 'gb-rich-markdown', 'aria-label': ariaLabel, spellcheck: 'false' } },
    onUpdate: ({ editor: instance }) => {
      // Entities the codec shows as characters or leaves as text come back the way the source spells them.
      const markdown = finishMarkdown(instance.getMarkdown(), valueRef.current);
      lastEmittedRef.current = markdown;
      onChangeRef.current(markdown);
    },
    onBlur: () => onSaveRef.current(),
  });
  // External content (reload from disk, undo of another surface) replaces the document unless the
  // change originated here; the store never pushes a reload over unsaved edits.
  useEffect(() => {
    if (!editor || editor.isDestroyed) return;
    if (value === lastEmittedRef.current) return;
    editor.commands.setContent(decodeNbspEntity(value), { contentType: 'markdown', emitUpdate: false });
    lastEmittedRef.current = null;
  }, [editor, value]);
  useEffect(() => () => { lastEmittedRef.current = null; }, []);

  return (
    <div className="flex h-full min-h-0 flex-col" data-rich-markdown-editor="true">
      <RichMarkdownToolbar editor={editor} trailing={trailing} />
      <div className="min-h-0 flex-1 overflow-auto px-6 py-4">
        <RichImageResolutionProvider resolve={resolveImageSrc ?? resolveForSerializer}>
          {editor ? <SelectionMenu editor={editor} /> : null}
          <EditorContent editor={editor} />
        </RichImageResolutionProvider>
      </div>
    </div>
  );
}

/** Heading levels offered side by side in the selection menu; the toolbar dropdown has all six. */
const BUBBLE_HEADINGS = [0, 1, 2, 3] as const;

/** Selection menu: the formatting a text selection most often needs, one key or click away. */
function SelectionMenu({ editor }: { editor: Editor }) {
  const { t } = useTranslation();
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [linkInput, setLinkInput] = useState(false);
  const [url, setUrl] = useState('');
  // Same conditions as the plugin's default (non-empty text selection, editor focused or the
  // focus inside the menu itself so its link field can be typed into), minus code and images.
  const shouldShow = ({ view, state, from, to }: { view: { hasFocus: () => boolean }; state: { selection: { empty: boolean } }; from: number; to: number }) => {
    const { selection } = state;
    const isEmptyTextBlock = !editor.state.doc.textBetween(from, to).length && isTextSelection(selection);
    const isChildOfMenu = Boolean(menuRef.current?.contains(document.activeElement));
    if (!(view.hasFocus() || isChildOfMenu) || selection.empty || isEmptyTextBlock || !editor.isEditable) return false;
    return !editor.isActive('codeBlock') && !editor.isActive('image');
  };
  const submitLink = () => {
    const trimmed = url.trim();
    if (trimmed) editor.chain().focus().extendMarkRange('link').setLink({ href: trimmed }).run();
    setLinkInput(false);
    setUrl('');
  };
  const setHeading = (level: (typeof BUBBLE_HEADINGS)[number]) => (level === 0
    ? editor.chain().focus().setParagraph().run()
    : editor.chain().focus().toggleHeading({ level }).run());
  const headingLabel = (level: number) => (level === 0
    ? t('workspace.filesPanel.richMarkdown.paragraph')
    : t('workspace.filesPanel.richMarkdown.heading', { level }));
  return (
    <BubbleMenu ref={menuRef} editor={editor} shouldShow={shouldShow} className="gb-rich-markdown-bubble" options={{ placement: 'top', offset: 8 }}>
      <BubbleButton label={t('workspace.filesPanel.richMarkdown.bold')} active={editor.isActive('bold')} onPress={() => editor.chain().focus().toggleBold().run()}><Bold className="size-3.5" /></BubbleButton>
      <BubbleButton label={t('workspace.filesPanel.richMarkdown.italic')} active={editor.isActive('italic')} onPress={() => editor.chain().focus().toggleItalic().run()}><Italic className="size-3.5" /></BubbleButton>
      <BubbleButton label={t('workspace.filesPanel.richMarkdown.strike')} active={editor.isActive('strike')} onPress={() => editor.chain().focus().toggleStrike().run()}><Strikethrough className="size-3.5" /></BubbleButton>
      <BubbleButton label={t('workspace.filesPanel.richMarkdown.inlineCode')} active={editor.isActive('code')} onPress={() => editor.chain().focus().toggleCode().run()}><Code className="size-3.5" /></BubbleButton>
      <span className="mx-0.5 h-4 w-px bg-border/70" aria-hidden="true" />
      <span className="flex items-center" role="group" aria-label={t('workspace.filesPanel.richMarkdown.headingLabel')}>
        {BUBBLE_HEADINGS.map((level) => (
          <BubbleButton key={level} label={headingLabel(level)} dataHeadingLevel={level}
            active={level === 0 ? !editor.isActive('heading') : editor.isActive('heading', { level })}
            onPress={() => setHeading(level)}>
            <span className="text-[11px] font-medium leading-none">{level === 0 ? t('workspace.filesPanel.richMarkdown.paragraph') : `H${level}`}</span>
          </BubbleButton>
        ))}
      </span>
      <span className="mx-0.5 h-4 w-px bg-border/70" aria-hidden="true" />
      {editor.isActive('link') ? (
        <BubbleButton label={t('workspace.filesPanel.richMarkdown.unlink')} onPress={() => editor.chain().focus().unsetLink().run()}><Unlink className="size-3.5" /></BubbleButton>
      ) : null}
      {linkInput ? (
        <form className="flex items-center gap-1" onSubmit={(event) => { event.preventDefault(); submitLink(); }}>
          <Input autoFocus value={url} onChange={(event) => setUrl(event.target.value)} placeholder="https://…" aria-label={t('workspace.filesPanel.richMarkdown.link')} className="h-6 w-40 text-xs" onKeyDown={(event) => { if (event.key === 'Escape') { setLinkInput(false); setUrl(''); } }} />
          <button type="submit" className="gb-rich-markdown-bubble-button gb-rich-markdown-bubble-confirm">{t('common.confirm')}</button>
        </form>
      ) : (
        <BubbleButton label={t('workspace.filesPanel.richMarkdown.link')} active={editor.isActive('link')} onPress={() => setLinkInput(true)}><Link2 className="size-3.5" /></BubbleButton>
      )}
    </BubbleMenu>
  );
}

function BubbleButton({ label, active, onPress, dataHeadingLevel, children }: { label: string; active?: boolean; onPress: () => void; dataHeadingLevel?: number; children: ReactNode }) {
  return (
    <button type="button" className={cn('gb-rich-markdown-bubble-button', active && 'is-active', dataHeadingLevel !== undefined && 'gb-rich-markdown-bubble-text')} aria-label={label} aria-pressed={active}
      data-bubble-heading={dataHeadingLevel} onMouseDown={(event) => event.preventDefault()} onClick={onPress}>
      {children}
    </button>
  );
}
