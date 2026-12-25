import { getSchema, type AnyExtension } from '@tiptap/core';
import { MarkdownManager } from '@tiptap/markdown';
import { marked } from 'marked';

import { richMarkdownExtensions } from './extensions';
import { RICH_MARKDOWN_MAX_BYTES, utf8ByteLength } from './limits';

/**
 * Comparison form for a quick answer: it tolerates exactly what the serializer normalizes on the
 * surface — trailing spaces, runs of blank lines, and the emphasis delimiter (`_x_` is `*x*` in
 * CommonMark). Code is never touched, so `snake_case` inside backticks stays meaningful.
 */
export function normalizeMarkdownForComparison(text: string): string {
  return normalizeEmphasisDelimiters(text)
    .replace(/\r\n/g, '\n')
    .split('\n')
    .map((line) => line.replace(/[ \t]+$/u, ''))
    .join('\n')
    .replace(/\n{3,}/gu, '\n\n')
    .replace(/^\n+/u, '')
    .trimEnd();
}

function normalizeEmphasisDelimiters(text: string): string {
  const parts = text.split(/(```[\s\S]*?(?:```|$)|`[^`\n]*`)/gu);
  return parts
    .map((part, index) => {
      if (index % 2 === 1) return part;
      // Re-run until stable so `___both___` (three marks) normalizes like the serializer writes it.
      let normalized = part;
      for (let pass = 0; pass < 3; pass += 1) {
        const next = normalized.replace(
          /(^|[^\w\\])(_{1,2})(?=\S)([\s\S]*?\S)\2(?=[^\w]|$)/gu,
          (_match, before: string, delimiter: string, inner: string) => {
            const marker = '*'.repeat(delimiter.length);
            return `${before}${marker}${inner}${marker}`;
          },
        );
        if (next === normalized) break;
        normalized = next;
      }
      return normalized;
    })
    .join('');
}

const NAMED_ENTITY = /&([a-zA-Z][a-zA-Z0-9]*);/g;
const ESCAPED_ENTITY = /&amp;([a-zA-Z][a-zA-Z0-9]*);/g;
const NBSP = '\u00a0';

const spellsNbspAsEntity = (source: string) => source.includes('&nbsp;') && !source.includes(NBSP);

/**
 * `&nbsp;` is the one named entity that reads as a space. When the source spells every non-breaking
 * space as the entity, the editor gets the character (so it shows a space) and the markdown gets the
 * entity back; a source that already contains the character keeps both exactly as written.
 */
export function decodeNbspEntity(source: string): string {
  return spellsNbspAsEntity(source) ? source.replaceAll('&nbsp;', NBSP) : source;
}

export function encodeNbspEntity(markdown: string, source: string): string {
  return spellsNbspAsEntity(source) ? markdown.replaceAll(NBSP, '&nbsp;') : markdown;
}

/**
 * The parser decodes only `&amp;`, `&lt;`, `&gt;`, `&quot;` and numeric entities; any other named
 * entity (`&nbsp;`, `&copy;`) stays as text and the serializer escapes its ampersand, which would
 * render as literal text. Entities the source actually used are written back as entities.
 */
export function restoreUndecodedEntities(markdown: string, source: string): string {
  if (!markdown.includes('&amp;')) return markdown;
  const names = new Set<string>();
  for (const match of source.matchAll(NAMED_ENTITY)) names.add(match[1]);
  if (names.size === 0) return markdown;
  return markdown.replace(ESCAPED_ENTITY, (match, name: string) => (names.has(name) ? `&${name};` : match));
}

/** `marked` is the reference renderer: both the source and the editor's Markdown go through it. */
const REFERENCE_OPTIONS = { gfm: true, async: false } as const;

export function renderMarkdownForComparison(markdown: string): string {
  return marked.parse(markdown, REFERENCE_OPTIONS) as string;
}

/** True when the source relies on link reference or footnote definitions, which the editor would drop. */
export function hasReferenceDefinitions(source: string): boolean {
  return Object.keys(marked.lexer(source, REFERENCE_OPTIONS).links ?? {}).length > 0;
}

const CODE = /```[\s\S]*?(?:```|$)|~~~[\s\S]*?(?:~~~|$)|`[^`\n]*`/g;
const FOOTNOTE = /\[\^[^\]\s]+\]/;

/** Footnote references and definitions (`[^note]`) read as plain text to the reference renderer but are footnotes elsewhere. */
export function hasFootnotes(source: string): boolean {
  return FOOTNOTE.test(source.replace(CODE, ''));
}

const CODE_BLOCK = /<pre>[\s\S]*?<\/pre>/g;
const ITEM_BLOCKS = 'ul|ol|pre|blockquote|table|hr';
/** A paragraph opening directly inside a list item, or after a nested block of that item. */
const ITEM_PARAGRAPH_OPEN = new RegExp(`(<li>|<\\/(?:${ITEM_BLOCKS})>)\\s*<p>`, 'g');
/** A paragraph closing directly inside a list item, or before a nested block of that item. */
const ITEM_PARAGRAPH_CLOSE = new RegExp(`<\\/p>\\s*(<\\/li>|<(?:${ITEM_BLOCKS})\\b[^>]*>)`, 'g');
const ENTITY = /&#(\d{1,7});|&#[xX]([0-9a-fA-F]{1,6});|&nbsp;/g;

const codePoint = (value: number) => {
  try {
    return String.fromCodePoint(value);
  } catch {
    return '�';
  }
};

/**
 * Two renderings are the same document when they differ only in ways the editor normalizes: the
 * whitespace between blocks, line wrapping inside a paragraph, the entity spelling of a character,
 * whitespace at the edges of a code span (the serializer moves it outside the span), and the
 * paragraphs a loose list wraps around list item content (the serializer writes tight lists). Code
 * blocks are compared verbatim, since their whitespace is meaning.
 */
export function normalizeRenderedHtml(html: string): string {
  const codeBlocks: string[] = [];
  // Code blocks sit out the whitespace rules behind an empty stand-in, then return verbatim.
  const placeholder = (index: number) => `<pre data-gb="${index}"></pre>`;
  return html
    .replace(CODE_BLOCK, (block) => {
      codeBlocks.push(block);
      return placeholder(codeBlocks.length - 1);
    })
    // Paragraph boundaries inside a list item stay visible; the wrappers themselves do not matter.
    .replace(/<\/p>\s*<p>/g, '\u0001')
    .replace(ITEM_PARAGRAPH_OPEN, '$1')
    .replace(ITEM_PARAGRAPH_CLOSE, '$1')
    .replace(/<code>(\s+)/g, '$1<code>')
    .replace(/(\s+)<\/code>/g, '</code>$1')
    .replace(/<p>\s+/g, '<p>')
    .replace(/\s+<\/p>/g, '</p>')
    // Whitespace at a list item's edges surrounds its block content and renders to nothing.
    .replace(/(<li>)\s+/g, '$1')
    .replace(/\s+(<\/li>)/g, '$1')
    .replace(ENTITY, (match, decimal: string | undefined, hex: string | undefined) => {
      if (decimal !== undefined) return codePoint(Number(decimal));
      if (hex !== undefined) return codePoint(parseInt(hex, 16));
      return '\u00a0';
    })
    .replace(/\s+/g, ' ')
    .replace(/<pre data-gb="(\d+)"><\/pre>/g, (_match, index: string) => codeBlocks[Number(index)] ?? '')
    .trim();
}

export function rendersAlike(markdown: string, source: string): boolean {
  if (normalizeMarkdownForComparison(markdown) === normalizeMarkdownForComparison(source)) return true;
  return normalizeRenderedHtml(renderMarkdownForComparison(markdown)) === normalizeRenderedHtml(renderMarkdownForComparison(source));
}

// Keys are whole documents (up to 1 MiB each), so the cache stays small: the idle check and the
// activate check for the same document are the only repeats in practice.
const roundTripCache = new Map<string, boolean>();
const ROUND_TRIP_CACHE_ENTRIES = 4;

/** Parses with the shared schema and rejects documents the schema cannot hold (a structure change, not formatting). */
export function parseRichMarkdown(source: string) {
  const extensions = richMarkdownExtensions();
  const manager = new MarkdownManager({ extensions, markedOptions: { gfm: true } });
  const document = manager.parse(decodeNbspEntity(source));
  // An empty document is the editor's blank page; the schema's `block+` would reject it.
  if (document.content?.length) getSchema(extensions).nodeFromJSON(document).check();
  return { document, markdown: finishMarkdown(manager.serialize(document), source) };
}

/** The editor's markdown as the file should hold it: entity spellings the source used are written back. */
export function finishMarkdown(markdown: string, source: string): string {
  return restoreUndecodedEntities(encodeNbspEntity(markdown, source), source);
}

/**
 * Whether the rich editor can edit `source` without changing what the document says: parse →
 * schema check → serialize must render to the same HTML, with the raw constructs the schema keeps
 * verbatim (HTML, front matter). Anything the editor would silently drop — link reference
 * definitions, footnotes — fails here and the file stays on 预览｜源码.
 */
export function markdownRoundTrips(source: string): boolean {
  const cached = roundTripCache.get(source);
  if (cached !== undefined) return cached;
  let result = false;
  try {
    result = rendersAlike(parseRichMarkdown(source).markdown, source) && !hasReferenceDefinitions(source) && !hasFootnotes(source);
  } catch {
    result = false;
  }
  if (roundTripCache.size >= ROUND_TRIP_CACHE_ENTRIES) roundTripCache.delete(roundTripCache.keys().next().value as string);
  roundTripCache.set(source, result);
  return result;
}

export interface RichMarkdownEligibility {
  eligible: boolean;
  /** Why the rich editor is withheld, for the disabled switch option's tooltip. */
  reason: 'size' | 'not-lossless' | null;
}

export function richMarkdownEligibility(source: string): RichMarkdownEligibility {
  if (utf8ByteLength(source) > RICH_MARKDOWN_MAX_BYTES) return { eligible: false, reason: 'size' };
  if (!markdownRoundTrips(source)) return { eligible: false, reason: 'not-lossless' };
  return { eligible: true, reason: null };
}
