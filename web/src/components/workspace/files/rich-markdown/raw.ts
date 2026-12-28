import { Node, mergeAttributes, type MarkdownParseHelpers } from '@tiptap/core';
import Image from '@tiptap/extension-image';
import { ORDERED_LIST_MARKER_PATTERN } from '@tiptap/extension-list';
import { toMarkdown } from 'mdast-util-to-markdown';
import Link from '@tiptap/extension-link';
import Paragraph from '@tiptap/extension-paragraph';
import Code from '@tiptap/extension-code';
import { richImageNodeView } from './RichImageNodeView';

/**
 * Markdown the schema has no rich equivalent for is kept verbatim. Block HTML reaches the parser as
 * marked `html` tokens; inline HTML needs a tokenizer, because marked would otherwise pair the tags
 * and hand them to the schema as rich text that does not serialize back the way it was written.
 */
const ATTRIBUTE_SOURCE = '\\s+[a-zA-Z:_][\\w.:-]*(?:\\s*=\\s*"[^"]*"|\\s*=\\s*\'[^\']*\'|\\s*=\\s*[^\\s"\'=<>`]+)?';
/** CommonMark's raw inline HTML grammar: comment, closing tag, open tag, processing instruction, declaration, CDATA. */
const RAW_INLINE_HTML = new RegExp([
  '^<!--(?:-?>|[\\s\\S]*?-->)',
  '^</[a-zA-Z][\\w:-]*\\s*>',
  `^<[a-zA-Z][\\w-]*(?:${ATTRIBUTE_SOURCE})*?\\s*/?>`,
  '^<\\?[\\s\\S]*?\\?>',
  '^<![a-zA-Z]+\\s[\\s\\S]*?>',
  '^<!\\[CDATA\\[[\\s\\S]*?\\]\\]>',
].join('|'));
/** YAML or TOML front matter: a `---` fence that opens the document and the first line after it that closes. */
const FRONT_MATTER = /^---[ \t]*\n[\s\S]*?(?:\n(?:---|\.\.\.)[ \t]*(?:\n|$))/;

/** The raw text is the attribute and the element's text content, so copy and paste keep it whole. */
function rawTextAttribute() {
  return {
    value: {
      default: '',
      parseHTML: (element: HTMLElement) => element.textContent ?? '',
      renderHTML: () => ({}),
    },
  };
}

const rawTextOf = (token: { text?: string; raw?: string }, trimTrailingLines = false) => {
  const text = String(token.text ?? token.raw ?? '');
  return trimTrailingLines ? text.replace(/\n+$/, '') : text;
};

/** A link wrapping a node (image, raw HTML) instead of text: text cannot be a mark's content for those, so the mark rides on the node. */
function linkAround(node: { marks?: Array<{ type: string; attrs?: Record<string, unknown> }> }, text: string) {
  const link = node.marks?.find((mark) => mark.type === 'link');
  if (!link) return text;
  const href = String(link.attrs?.href ?? '');
  const title = String(link.attrs?.title ?? '').replace(/["\\]/g, '\\$&');
  return title ? `[${text}](${href} "${title}")` : `[${text}](${href})`;
}

export const HtmlBlock = Node.create({
  name: 'htmlBlock',
  group: 'block',
  atom: true,
  parseHTML: () => [{ tag: 'pre[data-raw="html"]', preserveWhitespace: 'full' }],
  renderHTML({ node }) {
    return ['pre', { 'data-raw': 'html', class: 'gb-raw-html' }, ['code', {}, node.attrs.value]];
  },
  addAttributes: rawTextAttribute,
  markdownTokenName: 'html',
  parseMarkdown: (token, helpers: MarkdownParseHelpers) => (token.block
    ? helpers.createNode('htmlBlock', { value: rawTextOf(token, true) })
    : []),
  renderMarkdown: (node: { attrs?: { value?: string } }) => node.attrs?.value ?? '',
});

export const HtmlInline = Node.create({
  name: 'htmlInline',
  group: 'inline',
  inline: true,
  atom: true,
  marks: 'link',
  parseHTML: () => [{ tag: 'code[data-raw="html"]', priority: 51, preserveWhitespace: 'full' }],
  renderHTML({ node }) {
    return ['code', { 'data-raw': 'html', class: 'gb-raw-html-inline' }, node.attrs.value];
  },
  addAttributes: rawTextAttribute,
  parseMarkdown: (token, helpers: MarkdownParseHelpers) => helpers.createNode('htmlInline', { value: rawTextOf(token) }),
  renderMarkdown: (node: { attrs?: { value?: string }; marks?: Array<{ type: string; attrs?: Record<string, unknown> }> }) => linkAround(node, node.attrs?.value ?? ''),
  markdownTokenizer: {
    name: 'htmlInline',
    level: 'inline',
    start: (src) => src.indexOf('<'),
    tokenize: (src) => {
      const match = RAW_INLINE_HTML.exec(src);
      if (!match) return;
      return { type: 'htmlInline', raw: match[0] };
    },
  },
});

export const FrontMatter = Node.create({
  name: 'frontMatter',
  group: 'block',
  atom: true,
  parseHTML: () => [{ tag: 'pre[data-raw="front-matter"]', preserveWhitespace: 'full' }],
  renderHTML({ node }) {
    return ['pre', { 'data-raw': 'front-matter', class: 'gb-raw-html' }, ['code', {}, node.attrs.value]];
  },
  addAttributes: rawTextAttribute,
  parseMarkdown: (token, helpers: MarkdownParseHelpers) => helpers.createNode('frontMatter', { value: rawTextOf(token, true) }),
  renderMarkdown: (node: { attrs?: { value?: string } }) => node.attrs?.value ?? '',
  markdownTokenizer: {
    name: 'frontMatter',
    level: 'block',
    start: () => -1,
    tokenize: (src, tokens) => {
      // Front matter opens a document; a `---` anywhere else is a rule or a setext underline.
      if (tokens.length > 0) return;
      const match = FRONT_MATTER.exec(src);
      if (!match) return;
      return { type: 'frontMatter', raw: match[0], text: match[0] };
    },
  },
});

/**
 * Links keep text as marked text; an image inside a link (badges, linked logos) cannot be a mark's
 * content, so the link is attached to the image node itself and rendered around it.
 */
export const RichLink = Link.extend({
  parseMarkdown(token, helpers: MarkdownParseHelpers) {
    const attrs = { href: token.href, title: token.title || null };
    const content = helpers.parseInline(token.tokens || []);
    if (content.every((node) => node.type === 'text')) return helpers.applyMark('link', content, attrs);
    return content.map((node) => ({ ...node, marks: [...(node.marks ?? []), { type: 'link', attrs }] }));
  },
});

/**
 * The stock code mark excludes every other mark, so `` **`code`** `` and linked code would be
 * refused by the schema; in Markdown they are ordinary nesting.
 */
export const RichCode = Code.extend({ excludes: 'code' });

/**
 * The stock paragraph lifts an image that stands alone into the parent as a block node, which only
 * a block image may be; here images are inline and stay in their paragraph.
 */
// Tiptap already escapes inline delimiters and encodes angle brackets, but not the
// literal prefixes that can start a *block*. Pass only that plain-text span to mdast;
// marks, raw HTML, image destinations and entity spellings keep their own serializers.
const blockPrefix = new RegExp(`^[ \\t]*(?:[#+=-]+|(?:${ORDERED_LIST_MARKER_PATTERN})[.)])(?=[ \\t]|$)`, 'm');
// The editor's dialect accepts alpha and Roman list markers as well as CommonMark numerals.
const paragraphEscapes = { unsafe: ['.', ')'].map((character) => ({ atBreak: true, before: ORDERED_LIST_MARKER_PATTERN, character })) };

export const RichParagraph = Paragraph.extend({
  renderMarkdown(node, helpers, context) {
    const children = node.content ?? [];
    let from = 0;
    let result = '';
    for (let index = 0; index < children.length; index++) {
      const child = children[index];
      if (child.type !== 'text' || child.marks?.length || !blockPrefix.test(child.text ?? '')) continue;
      result += helpers.renderChildren(children.slice(from, index));
      const lineStart = !result || result.endsWith('\n');
      result += helpers.renderChildren([child]).replace(new RegExp(blockPrefix, 'gm'), (prefix, at: number) => (
        at === 0 && !lineStart ? prefix : toMarkdown({ type: 'paragraph', children: [{ type: 'text', value: prefix }] }, paragraphEscapes).trimEnd()
      ));
      from = index + 1;
    }
    return from ? result + helpers.renderChildren(children.slice(from)) : this.parent!(node, helpers, context);
  },
  parseMarkdown(token, helpers: MarkdownParseHelpers) {
    const content = helpers.parseInline(token.tokens || []);
    const [only] = content;
    // The serializer writes an empty paragraph as `&nbsp;`, its own placeholder for a blank line.
    const empty = content.length === 1 && only.type === 'text' && (only.text === '&nbsp;' || only.text === '\u00a0');
    return helpers.createNode('paragraph', undefined, empty ? [] : content);
  },
});

/**
 * Images are inline, as in Markdown: several on consecutive lines share one paragraph and a link
 * can wrap one.
 *
 * The DOM goes through a React node view (`RichImageNodeView`): the raw address stays in the node
 * attributes — the Markdown never changes behind the user's back — and the `<img src>` is only
 * ever the address the host resolved (a local preview grant or a trusted remote host). Without a
 * permitted address the node shows a placeholder instead of writing the raw src into the DOM.
 * `renderHTML` (used when the serializer materializes the document outside the editor) follows
 * the same rule: no resolved address, no src attribute.
 */
export function createRichImage(resolveImageSrc?: (src: string) => string | null) {
  return Image.extend({
    marks: 'link',
    renderHTML({ HTMLAttributes, node }) {
      const raw = String(node.attrs.src ?? '');
      const resolved = resolveImageSrc?.(raw);
      const attrs = mergeAttributes(this.options.HTMLAttributes, HTMLAttributes, { 'data-raw-src': raw });
      delete attrs.src;
      delete attrs.srcset;
      return resolved ? ['img', { ...attrs, src: resolved }] : ['span', { 'data-raw-src': raw }, String(node.attrs.alt || raw)];
    },
    renderMarkdown(node) {
      const image = toMarkdown({ type: 'image', url: node.attrs?.src ?? '', alt: node.attrs?.alt, title: node.attrs?.title });
      return linkAround(node, image.trimEnd());
    },
    addNodeView() {
      return richImageNodeView();
    },
  }).configure({ allowBase64: true, inline: true });
}
