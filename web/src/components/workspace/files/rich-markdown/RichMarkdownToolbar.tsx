import { useEffect, useRef, useState, type ReactNode } from 'react';
import { type Editor, useEditorState } from '@tiptap/react';
import { useTranslation } from 'react-i18next';
import {
  Bold, ChevronDown, Code, Heading1, Heading2, Heading3, Heading4, Heading5, Heading6, Image as ImageIcon, Italic,
  Link2, List, ListChecks, ListOrdered, Minus, MoreHorizontal, Pilcrow, Quote, Redo2, RemoveFormatting, SquareCode,
  Strikethrough, Table as TableIcon, Underline as UnderlineIcon, Undo2, Unlink,
} from 'lucide-react';
import { Button } from '@/components/ui/button';
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuSeparator, DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { Popover, PopoverAnchor, PopoverContent } from '@/components/ui/popover';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { cn } from '@/lib/utils';

/** Formatting groups in toolbar order; a separator sits between neighbouring groups. */
const GROUP = { marks: 0, blocks: 1, insert: 2, history: 3, clean: 4 } as const;
type Group = (typeof GROUP)[keyof typeof GROUP];

/** Active states the toolbar shows; compared deeply so the row only re-renders on a change. */
interface Flags {
  ready: boolean;
  heading: HeadingLevel;
  bold: boolean;
  italic: boolean;
  strike: boolean;
  underline: boolean;
  code: boolean;
  bulletList: boolean;
  orderedList: boolean;
  taskList: boolean;
  blockquote: boolean;
  codeBlock: boolean;
  link: boolean;
  table: boolean;
}

const INACTIVE_FLAGS: Flags = { ready: false, heading: 0, bold: false, italic: false, strike: false, underline: false, code: false, bulletList: false, orderedList: false, taskList: false, blockquote: false, codeBlock: false, link: false, table: false };

interface Tool {
  id: string;
  label: string;
  icon: ReactNode;
  group: Group;
  active: () => boolean;
  run: () => void;
  /** Tools that only make sense in a context (unlink on a link) are hidden outside it. */
  visible?: () => boolean;
}

/** Row geometry in CSS pixels; mirrors the fixed sizes in the class list below. */
const TOOL_SLOT_WIDTH = 30;
const SEPARATOR_WIDTH = 9;
const TOOLBAR_PADDING = 16;
const HEADING_WIDTH = 60;
/** Space between the last tool and the host's trailing controls. */
const TRAILING_GAP = 8;
const TOOL_BUTTON_CLASS = 'size-7 shrink-0';

/**
 * How many tools fit the row. With no measurement yet everything is shown (the first paint then
 * corrects); otherwise the heading picker and separators are reserved, and — once anything
 * overflows — the 「更多」button and its separator too, before tools are counted.
 */
export function fitCount(width: number, groups: Group[], trailingWidth = 0): number {
  if (width <= 0) return groups.length;
  const cost = (index: number) => TOOL_SLOT_WIDTH + (index > 0 && groups[index] !== groups[index - 1] ? SEPARATOR_WIDTH : 0);
  const base = TOOLBAR_PADDING + HEADING_WIDTH + SEPARATOR_WIDTH + (trailingWidth > 0 ? trailingWidth + TRAILING_GAP : 0);
  let total = base;
  for (let index = 0; index < groups.length; index += 1) total += cost(index);
  if (total <= width) return groups.length;
  let budget = base + SEPARATOR_WIDTH + TOOL_SLOT_WIDTH;
  let count = 0;
  for (let index = 0; index < groups.length; index += 1) {
    const next = budget + cost(index);
    if (next > width) break;
    budget = next;
    count += 1;
  }
  return count;
}

/**
 * The heading picker and the formatting row of the rich Markdown editor, in the shape users know
 * from Obsidian: a heading dropdown (正文 / 一级 … 六级) followed by one single row that never
 * wraps — whatever does not fit the container moves, in order, into a「更多」menu.
 */
export function RichMarkdownToolbar({ editor, trailing, className }: { editor: Editor | null; trailing?: ReactNode; className?: string }) {
  const { t } = useTranslation();
  const containerRef = useRef<HTMLDivElement | null>(null);
  const trailingRef = useRef<HTMLDivElement | null>(null);
  const [width, setWidth] = useState(0);
  const [trailingWidth, setTrailingWidth] = useState(0);
  useEffect(() => {
    const element = containerRef.current;
    if (!element || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width));
    observer.observe(element);
    const trailingElement = trailingRef.current;
    let trailingObserver: ResizeObserver | undefined;
    if (trailingElement) {
      trailingObserver = new ResizeObserver(([entry]) => setTrailingWidth(entry.contentRect.width));
      trailingObserver.observe(trailingElement);
      if (trailingElement.clientWidth > 0) setTrailingWidth(trailingElement.clientWidth);
    }
    // jsdom reports 0 (unmeasured); a real container reports its width before the first callback.
    const initial = element.clientWidth;
    if (initial > 0) setWidth(initial);
    return () => { observer.disconnect(); trailingObserver?.disconnect(); };
  }, []);
  const [target, setTarget] = useState<TargetKind | null>(null);

  const ready = Boolean(editor && !editor.isDestroyed);
  // Active flags are read on every transaction through a selector with deep equality, so the row
  // re-renders only when a flag (bold on, heading level, link under the caret…) actually changes.
  const flags: Flags = useEditorState({
    editor,
    selector: ({ editor: instance }): Flags => !instance || instance.isDestroyed
      ? INACTIVE_FLAGS
      : {
          ready: true,
          heading: HEADING_LEVELS.slice(1).find((level) => instance.isActive('heading', { level })) ?? 0,
          bold: instance.isActive('bold'),
          italic: instance.isActive('italic'),
          strike: instance.isActive('strike'),
          underline: instance.isActive('underline'),
          code: instance.isActive('code'),
          bulletList: instance.isActive('bulletList'),
          orderedList: instance.isActive('orderedList'),
          taskList: instance.isActive('taskList'),
          blockquote: instance.isActive('blockquote'),
          codeBlock: instance.isActive('codeBlock'),
          link: instance.isActive('link'),
          table: instance.isActive('table'),
        },
  }) ?? INACTIVE_FLAGS;
  const active = (name: keyof Flags) => () => flags[name] === true;
  const toggle = (command: (chain: ReturnType<Editor['chain']>) => ReturnType<Editor['chain']>) => () => {
    if (ready) command(editor!.chain().focus()).run();
  };
  const tools: Tool[] = [
    { id: 'bold', label: t('workspace.filesPanel.richMarkdown.bold'), icon: <Bold className="size-3.5" />, group: GROUP.marks, active: active('bold'), run: toggle((chain) => chain.toggleBold()) },
    { id: 'italic', label: t('workspace.filesPanel.richMarkdown.italic'), icon: <Italic className="size-3.5" />, group: GROUP.marks, active: active('italic'), run: toggle((chain) => chain.toggleItalic()) },
    { id: 'strike', label: t('workspace.filesPanel.richMarkdown.strike'), icon: <Strikethrough className="size-3.5" />, group: GROUP.marks, active: active('strike'), run: toggle((chain) => chain.toggleStrike()) },
    { id: 'underline', label: t('workspace.filesPanel.richMarkdown.underline'), icon: <UnderlineIcon className="size-3.5" />, group: GROUP.marks, active: active('underline'), run: toggle((chain) => chain.toggleUnderline()) },
    { id: 'code', label: t('workspace.filesPanel.richMarkdown.inlineCode'), icon: <Code className="size-3.5" />, group: GROUP.marks, active: active('code'), run: toggle((chain) => chain.toggleCode()) },
    { id: 'bulletList', label: t('workspace.filesPanel.richMarkdown.bulletList'), icon: <List className="size-3.5" />, group: GROUP.blocks, active: active('bulletList'), run: toggle((chain) => chain.toggleBulletList()) },
    { id: 'orderedList', label: t('workspace.filesPanel.richMarkdown.orderedList'), icon: <ListOrdered className="size-3.5" />, group: GROUP.blocks, active: active('orderedList'), run: toggle((chain) => chain.toggleOrderedList()) },
    { id: 'taskList', label: t('workspace.filesPanel.richMarkdown.taskList'), icon: <ListChecks className="size-3.5" />, group: GROUP.blocks, active: active('taskList'), run: toggle((chain) => chain.toggleTaskList()) },
    { id: 'blockquote', label: t('workspace.filesPanel.richMarkdown.quote'), icon: <Quote className="size-3.5" />, group: GROUP.blocks, active: active('blockquote'), run: toggle((chain) => chain.toggleBlockquote()) },
    { id: 'codeBlock', label: t('workspace.filesPanel.richMarkdown.codeBlock'), icon: <SquareCode className="size-3.5" />, group: GROUP.blocks, active: active('codeBlock'), run: toggle((chain) => chain.toggleCodeBlock()) },
    { id: 'rule', label: t('workspace.filesPanel.richMarkdown.rule'), icon: <Minus className="size-3.5" />, group: GROUP.blocks, active: () => false, run: toggle((chain) => chain.setHorizontalRule()) },
    { id: 'link', label: t('workspace.filesPanel.richMarkdown.link'), icon: <Link2 className="size-3.5" />, group: GROUP.insert, active: active('link'), run: () => setTarget('link') },
    { id: 'unlink', label: t('workspace.filesPanel.richMarkdown.unlink'), icon: <Unlink className="size-3.5" />, group: GROUP.insert, active: () => false, visible: active('link'), run: toggle((chain) => chain.unsetLink()) },
    { id: 'image', label: t('workspace.filesPanel.richMarkdown.image'), icon: <ImageIcon className="size-3.5" />, group: GROUP.insert, active: () => false, run: () => setTarget('image') },
    { id: 'table', label: t('workspace.filesPanel.richMarkdown.table'), icon: <TableIcon className="size-3.5" />, group: GROUP.insert, active: active('table'), run: toggle((chain) => chain.insertTable({ rows: 3, cols: 3, withHeaderRow: true })) },
    { id: 'undo', label: t('workspace.filesPanel.richMarkdown.undo'), icon: <Undo2 className="size-3.5" />, group: GROUP.history, active: () => false, run: () => { if (ready) editor!.commands.undo(); } },
    { id: 'redo', label: t('workspace.filesPanel.richMarkdown.redo'), icon: <Redo2 className="size-3.5" />, group: GROUP.history, active: () => false, run: () => { if (ready) editor!.commands.redo(); } },
    { id: 'clear', label: t('workspace.filesPanel.richMarkdown.clearFormatting'), icon: <RemoveFormatting className="size-3.5" />, group: GROUP.clean, active: () => false, run: toggle((chain) => chain.unsetAllMarks()) },
  ].filter((tool) => (tool.visible ? tool.visible() : true));

  const visibleCount = fitCount(width, tools.map((tool) => tool.group), trailingWidth);
  const shown = tools.slice(0, visibleCount);
  const overflow = tools.slice(visibleCount);

  return (
    <div ref={containerRef} className={cn('flex shrink-0 items-center gap-0.5 overflow-hidden border-b border-border/50 px-2 py-1', className)} data-rich-markdown-toolbar="true" role="toolbar" aria-label={t('workspace.filesPanel.richMarkdown.toolbar')}>
      <HeadingMenu editor={editor} current={flags.heading as HeadingLevel} />
      <ToolbarSeparator />
      {shown.map((tool, index) => (
        <ToolbarSlot key={tool.id} tool={tool} separator={index > 0 && tool.group !== shown[index - 1]!.group} />
      ))}
      {overflow.length > 0 ? <MoreMenu tools={overflow} /> : null}
      {trailing ? (
        <div ref={trailingRef} data-rich-markdown-trailing="true" className="ml-auto flex shrink-0 items-center gap-0.5 rounded-md border border-border/50 bg-background/88 p-0.5 shadow-sm backdrop-blur">
          {trailing}
        </div>
      ) : null}
      <Popover open={target !== null} onOpenChange={(open) => { if (!open) setTarget(null); }}>
        <PopoverAnchor asChild><span className="w-0 shrink-0" aria-hidden="true" /></PopoverAnchor>
        <PopoverContent align="end" className="w-72 p-2">
          {target ? <TargetForm kind={target} editor={editor} onDone={() => setTarget(null)} /> : null}
        </PopoverContent>
      </Popover>
    </div>
  );
}

function ToolbarSlot({ tool, separator }: { tool: Tool; separator: boolean }) {
  return (
    <>
      {separator ? <ToolbarSeparator /> : null}
      <ToolButton label={tool.label} onPress={tool.run} active={tool.active()} dataTool={tool.id}>
        {tool.icon}
      </ToolButton>
    </>
  );
}

function ToolbarSeparator() {
  return <span className="mx-1 h-4 w-px shrink-0 bg-border/70" aria-hidden="true" />;
}

export function ToolButton({ label, onPress, active, disabled, dataTool, className, children }: {
  label: string;
  onPress: () => void;
  active?: boolean;
  disabled?: boolean;
  dataTool?: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button type="button" size="icon" variant="ghost" className={cn(TOOL_BUTTON_CLASS, active && 'bg-accent text-accent-foreground', className)}
          aria-label={label} aria-pressed={active} data-tool={dataTool} disabled={disabled}
          onMouseDown={(event) => event.preventDefault()} onClick={onPress}>
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent side="bottom">{label}</TooltipContent>
    </Tooltip>
  );
}

const HEADING_LEVELS = [0, 1, 2, 3, 4, 5, 6] as const;
export type HeadingLevel = (typeof HEADING_LEVELS)[number];
const HEADING_ICONS: Record<HeadingLevel, ReactNode> = {
  0: <Pilcrow className="size-3.5" />,
  1: <Heading1 className="size-3.5" />,
  2: <Heading2 className="size-3.5" />,
  3: <Heading3 className="size-3.5" />,
  4: <Heading4 className="size-3.5" />,
  5: <Heading5 className="size-3.5" />,
  6: <Heading6 className="size-3.5" />,
};

/** 正文 / 一级 … 六级标题 picker; the current level is checked in the menu and shown on the trigger. */
function HeadingMenu({ editor, current }: { editor: Editor | null; current: HeadingLevel }) {
  const { t } = useTranslation();
  const ready = Boolean(editor && !editor.isDestroyed);
  const labelOf = (level: HeadingLevel) => (level === 0
    ? t('workspace.filesPanel.richMarkdown.paragraph')
    : t('workspace.filesPanel.richMarkdown.heading', { level }));
  const apply = (level: HeadingLevel) => {
    if (!ready) return;
    if (level === 0) editor!.chain().focus().setParagraph().run();
    else editor!.chain().focus().toggleHeading({ level }).run();
  };
  return (
    <DropdownMenu>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <Button type="button" variant="ghost" className={cn('h-7 w-[52px] shrink-0 gap-1 px-1.5 text-xs', current !== 0 && 'bg-accent text-accent-foreground')}
              aria-label={`${t('workspace.filesPanel.richMarkdown.headingLabel')}: ${labelOf(current)}`} data-tool="heading" disabled={!ready}
              onMouseDown={(event) => event.preventDefault()}>
              {HEADING_ICONS[current]}
              <ChevronDown className="size-3" />
            </Button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent side="bottom">{labelOf(current)}</TooltipContent>
      </Tooltip>
      <DropdownMenuContent align="start" aria-label={t('workspace.filesPanel.richMarkdown.headingLabel')}>
        <DropdownMenuRadioGroup value={String(current)} onValueChange={(value) => apply(Number(value) as HeadingLevel)}>
          {HEADING_LEVELS.map((level) => (
            <DropdownMenuRadioItem key={level} value={String(level)} data-heading-level={level} className="gap-2 text-xs [&_svg]:size-3.5">
              {HEADING_ICONS[level]}
              {labelOf(level)}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/** Tools that did not fit the row, in their original order and grouping. */
function MoreMenu({ tools }: { tools: Tool[] }) {
  const { t } = useTranslation();
  return (
    <>
      <ToolbarSeparator />
      <DropdownMenu>
        <Tooltip>
          <TooltipTrigger asChild>
            <DropdownMenuTrigger asChild>
              <Button type="button" size="icon" variant="ghost" className={cn(TOOL_BUTTON_CLASS, 'gap-0.5')}
                aria-label={t('workspace.filesPanel.richMarkdown.more')} data-tool="more" onMouseDown={(event) => event.preventDefault()}>
                <MoreHorizontal className="size-3.5" />
                <ChevronDown className="size-3" />
              </Button>
            </DropdownMenuTrigger>
          </TooltipTrigger>
          <TooltipContent side="bottom">{t('workspace.filesPanel.richMarkdown.more')}</TooltipContent>
        </Tooltip>
        <DropdownMenuContent align="end" className="min-w-44">
          {tools.map((tool, index) => (
            <span key={tool.id}>
              {index > 0 && tool.group !== tools[index - 1]!.group ? <DropdownMenuSeparator className="my-1" /> : null}
              <DropdownMenuItem className="h-8 gap-2 text-xs" data-tool={tool.id} onSelect={() => tool.run()}>
                {tool.icon}
                <span className="min-w-0 flex-1">{tool.label}</span>
                {tool.active() ? <span className="size-1.5 rounded-full bg-primary" aria-hidden="true" /> : null}
              </DropdownMenuItem>
            </span>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    </>
  );
}

export type TargetKind = 'link' | 'image';

/** Link and image targets are typed into a popover, never into the document text. */
function TargetForm({ kind, editor, onDone }: { kind: TargetKind; editor: Editor | null; onDone: () => void }) {
  const { t } = useTranslation();
  const label = t(kind === 'link' ? 'workspace.filesPanel.richMarkdown.link' : 'workspace.filesPanel.richMarkdown.image');
  const placeholder = kind === 'link' ? 'https://…' : 'docs/overview.png';
  const [value, setValue] = useState('');
  const submit = () => {
    const target = value.trim();
    if (!target || !editor || editor.isDestroyed) return;
    if (kind === 'link') editor.chain().focus().extendMarkRange('link').setLink({ href: target }).run();
    else editor.chain().focus().setImage({ src: target, alt: '' }).run();
    onDone();
  };
  return (
    <form className="flex items-center gap-1.5" onSubmit={(event) => { event.preventDefault(); submit(); }}>
      <Input value={value} onChange={(event) => setValue(event.target.value)} placeholder={placeholder} aria-label={label} autoFocus className="h-7 text-xs" />
      <Button type="submit" size="sm" variant="secondary" className="h-7 px-2 text-xs" disabled={!value.trim()}>{t('common.confirm')}</Button>
    </form>
  );
}
