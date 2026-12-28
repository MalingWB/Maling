import type { AnyExtension } from '@tiptap/core';
import StarterKit from '@tiptap/starter-kit';
import { Markdown } from '@tiptap/markdown';
import { Table, TableCell, TableHeader, TableRow } from '@tiptap/extension-table';
import TaskList from '@tiptap/extension-task-list';
import TaskItem from '@tiptap/extension-task-item';
import CodeBlockLowlight from '@tiptap/extension-code-block-lowlight';
import { common, createLowlight } from 'lowlight';

import { FrontMatter, HtmlBlock, HtmlInline, RichCode, RichLink, RichParagraph, createRichImage } from './raw';

export { RICH_MARKDOWN_MAX_BYTES, utf8ByteLength } from './limits';

const lowlight = createLowlight(common);

// The stock tokenizer splits the remaining document into lines even for a non-list.
// Its own start predicate can reject those block probes without changing task-list parsing.
const taskTokenizer = TaskList.config.markdownTokenizer!;
const RichTaskList = TaskList.extend({
  markdownTokenizer: {
    ...taskTokenizer,
    tokenize(source, tokens, helpers) {
      if (typeof taskTokenizer.start === 'function' && taskTokenizer.start(source) !== 0) return;
      return taskTokenizer.tokenize(source, tokens, helpers);
    },
  },
});

export interface RichMarkdownExtensionOptions {
  /** Resolves an image `src` (workspace-relative paths) to something the editor can load. */
  resolveImageSrc?: (src: string) => string | null;
}

/**
 * The one extension set shared by the editor and the round-trip check: a document judged safe to
 * edit richly must be edited with exactly the schema it was judged with.
 */
export function richMarkdownExtensions(options: RichMarkdownExtensionOptions = {}): AnyExtension[] {
  return [
    Markdown.configure({ markedOptions: { gfm: true } }),
    StarterKit.configure({
      heading: { levels: [1, 2, 3, 4, 5, 6] },
      codeBlock: false,
      // The paragraph, code, link and image are replaced below: inline images stay in their
      // paragraph, code nests inside other marks, and a link can wrap an image or raw HTML.
      paragraph: false,
      code: false,
      link: false,
    }),
    RichParagraph,
    RichCode,
    RichLink.configure({ openOnClick: false, autolink: true, HTMLAttributes: { rel: 'noopener noreferrer nofollow', target: '_blank' } }),
    createRichImage(options.resolveImageSrc),
    HtmlBlock,
    HtmlInline,
    FrontMatter,
    Table.configure({ resizable: false }),
    TableRow,
    TableHeader,
    TableCell,
    RichTaskList,
    TaskItem.configure({ nested: true }),
    CodeBlockLowlight.configure({ lowlight }),
  ];
}
