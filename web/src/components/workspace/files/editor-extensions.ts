import { HighlightStyle, syntaxHighlighting, syntaxTree } from '@codemirror/language';
import type { EditorState, Extension } from '@codemirror/state';
import { RangeSetBuilder } from '@codemirror/state';
import { Decoration, EditorView, ViewPlugin, type DecorationSet, type ViewUpdate } from '@codemirror/view';
import { tags, type Tag } from '@lezer/highlight';
import { indentationMarkers } from '@replit/codemirror-indentation-markers';
import { CODE_TOKEN_NAMES, codeCssVariable, type CodeTokenName } from '@/theme-contract';

export const workspaceEditorTheme = EditorView.theme({
  '&': { height: '100%', backgroundColor: 'transparent', color: 'var(--foreground)' },
  '.cm-scroller': { fontFamily: 'var(--app-editor-font-family, ui-monospace)', fontSize: 'var(--app-editor-font-size, 13px)', lineHeight: 'var(--gb-theme-editor-line-height, 1.55)' },
  '.cm-content': { padding: '12px 0' },
  '.cm-gutters': { backgroundColor: 'transparent', color: 'var(--muted-foreground)', borderRight: '1px solid var(--workspace-editor-divider)' },
  '.cm-activeLine, .cm-activeLineGutter': { backgroundColor: 'var(--workspace-editor-active-line)' },
  '.cm-selectionBackground, &.cm-focused .cm-selectionBackground': { backgroundColor: 'var(--text-selection)' },
  // The drawn caret follows the text colour; the base theme hardcodes black (dark themes only
  // get its `#ddd` when they opt into its `dark` flag, which a CSS-variable theme cannot).
  '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--foreground)' },
  '.cm-deletedChunk, .cm-deletedLine': { backgroundColor: 'var(--workspace-editor-deleted-line)' },
  '.cm-insertedLine': { backgroundColor: 'var(--workspace-editor-inserted-line)' },
  '.cm-deletedText': { backgroundColor: 'var(--workspace-editor-deleted-text)' },
  '&.cm-merge-b .cm-changedText': {
    backgroundColor: 'var(--workspace-editor-inserted-text)',
    backgroundImage: 'none',
  },
  '.cm-deletedLineGutter': { color: 'var(--destructive)' },
  '.cm-changedLineGutter': { color: 'var(--gold-success)' },
  '.cm-collapsedLines': { margin: '3px 8px', border: '1px solid var(--workspace-editor-collapsed-border)', borderRadius: '8px', backgroundColor: 'var(--workspace-editor-collapsed-background)', color: 'var(--muted-foreground)' },
  '&.cm-focused': { outline: 'none' },
});

// Syntax colouring is driven by the theme contract's `code` palette (`--gb-code-*`). Chat code
// blocks consume the same variables through the Shiki CSS-variable theme, so one palette follows
// every built-in theme and colour scheme. Every rule names the palette token it consumes;
// `web/tests/workspace-code-highlight.test.ts` pins full palette coverage.
export interface CodeHighlightRule {
  readonly token: CodeTokenName;
  readonly tag: Tag | readonly Tag[];
  readonly italic?: boolean;
  readonly bold?: boolean;
  readonly underline?: boolean;
}

export const codeHighlightRules: readonly CodeHighlightRule[] = [
  { token: 'comment', tag: [tags.comment, tags.lineComment, tags.blockComment, tags.docComment], italic: true },
  // Shebangs, `<?php`, `<!DOCTYPE>`, YAML directives: metadata that reads like a comment.
  { token: 'comment', tag: [tags.meta, tags.documentMeta, tags.processingInstruction] },
  { token: 'annotation', tag: tags.annotation },
  // Declarations, storage and modifier keywords (`const`, `function`, `static`, `import`, `this`).
  { token: 'keyword', tag: [tags.keyword, tags.definitionKeyword, tags.moduleKeyword, tags.operatorKeyword, tags.modifier, tags.self, tags.typeOperator] },
  // Control flow reads as the strongest token in the file (`if`, `return`, `await`, `yield`).
  { token: 'controlKeyword', tag: [tags.controlKeyword, tags.controlOperator] },
  { token: 'string', tag: [tags.string, tags.docString, tags.character, tags.attributeValue, tags.special(tags.string), tags.monospace] },
  { token: 'constant', tag: [tags.escape, tags.bool, tags.null, tags.atom, tags.constant(tags.variableName), tags.constant(tags.propertyName)] },
  { token: 'number', tag: [tags.number, tags.integer, tags.float, tags.unit, tags.color] },
  { token: 'regexp', tag: tags.regexp },
  { token: 'type', tag: [tags.typeName, tags.className, tags.namespace, tags.standard(tags.typeName), tags.definition(tags.typeName), tags.standard(tags.propertyName)] },
  { token: 'function', tag: [tags.function(tags.variableName), tags.function(tags.propertyName), tags.definition(tags.function(tags.variableName)), tags.macroName] },
  { token: 'tagName', tag: tags.tagName },
  { token: 'attributeName', tag: tags.attributeName },
  { token: 'property', tag: [tags.propertyName, tags.definition(tags.propertyName), tags.labelName] },
  { token: 'variable', tag: [tags.variableName, tags.definition(tags.variableName), tags.local(tags.variableName), tags.special(tags.variableName), tags.standard(tags.variableName), tags.name] },
  { token: 'operator', tag: [tags.operator, tags.arithmeticOperator, tags.logicOperator, tags.bitwiseOperator, tags.compareOperator, tags.updateOperator, tags.definitionOperator, tags.derefOperator] },
  { token: 'punctuation', tag: [tags.punctuation, tags.separator, tags.bracket, tags.angleBracket, tags.squareBracket, tags.paren, tags.brace, tags.contentSeparator, tags.list] },
  { token: 'invalid', tag: [tags.invalid, tags.deleted] },
  { token: 'heading', tag: tags.heading, bold: true },
  { token: 'link', tag: [tags.link, tags.url], underline: true },
];

export function codeHighlightTokenCoverage(): ReadonlySet<string> {
  return new Set(codeHighlightRules.map((rule) => rule.token));
}

export function unusedCodeTokens(): string[] {
  const covered = codeHighlightTokenCoverage();
  return CODE_TOKEN_NAMES.filter((name) => !covered.has(name));
}

export const workspaceHighlightStyle = HighlightStyle.define(codeHighlightRules.map((rule) => ({
  tag: rule.tag,
  color: `var(${codeCssVariable(rule.token)})`,
  ...(rule.italic ? { fontStyle: 'italic' as const } : {}),
  ...(rule.bold ? { fontWeight: '600' as const } : {}),
  ...(rule.underline ? { textDecoration: 'underline' as const } : {}),
})));

export const workspaceSyntaxHighlighting = syntaxHighlighting(workspaceHighlightStyle);

// Indent guides follow the configured indent unit and only render for the visible viewport
// (`@replit/codemirror-indentation-markers`). Colours come from theme line tokens so every theme
// keeps a subtle guide; the active scope guide uses the stronger border token. The package picks
// its `light` branch unless a CodeMirror dark theme facet is installed, so both branches carry the
// same variables and the scheme switch happens through the tokens themselves.
export const workspaceIndentGuides: Extension = indentationMarkers({
  hideFirstIndent: true,
  markerType: 'codeOnly',
  colors: {
    light: 'var(--gold-line-soft)',
    dark: 'var(--gold-line-soft)',
    activeLight: 'var(--border)',
    activeDark: 'var(--border)',
  },
});

// Bracket pairs are coloured by the nesting depth of bracket-delimited syntax nodes: both halves
// of a pair resolve into the same node, so they share a colour while nested pairs cycle through
// three palette hues. Brackets inside comments and strings stay plain. Only the viewport is
// decorated, so the cost is O(visible brackets) per document or viewport change.
const BRACKET_DEPTH_CLASSES = ['gb-bracket-depth-0', 'gb-bracket-depth-1', 'gb-bracket-depth-2'] as const;
const BRACKET_PATTERN = /[(){}[\]]/g;
const BRACKET_PAIRS: Record<string, string> = { '(': ')', '[': ']', '{': '}' };
const LITERAL_NODE_PATTERN = /comment|string|regex|character|escape/iu;

export function bracketDepthAt(state: EditorState, from: number): number {
  // Side `1` resolves the node that starts at the bracket (the bracket token itself when the
  // grammar emits one), never the token that happens to end right before it.
  let node: import('@lezer/common').SyntaxNode | null = syntaxTree(state).resolveInner(from, 1);
  if (LITERAL_NODE_PATTERN.test(node?.name ?? '')) return -1;
  let depth = 0;
  const doc = state.doc;
  while (node) {
    if (node.to > node.from) {
      const opener = doc.sliceString(node.from, node.from + 1);
      if (BRACKET_PAIRS[opener] === doc.sliceString(node.to - 1, node.to)) depth += 1;
    }
    node = node.parent;
  }
  return depth;
}

function buildBracketDecorations(view: EditorView): DecorationSet {
  const builder = new RangeSetBuilder<Decoration>();
  const { state } = view;
  for (const range of view.visibleRanges) {
    const text = state.doc.sliceString(range.from, range.to);
    BRACKET_PATTERN.lastIndex = 0;
    for (let match = BRACKET_PATTERN.exec(text); match; match = BRACKET_PATTERN.exec(text)) {
      const from = range.from + match.index;
      const depth = bracketDepthAt(state, from);
      if (depth < 0) continue;
      builder.add(from, from + 1, Decoration.mark({ class: BRACKET_DEPTH_CLASSES[depth % BRACKET_DEPTH_CLASSES.length] }));
    }
  }
  return builder.finish();
}

/**
 * Whether a parse committed during this update. Lezer parses in time-sliced chunks and the parse
 * worker publishes progress as a transaction that changes neither the document nor the viewport
 * (it swaps the whole `Language.state` for one holding the new tree), so the committed tree is
 * detected by identity: transactions without a commit keep the very same tree object.
 */
function syntaxTreeCommitted(update: ViewUpdate): boolean {
  return syntaxTree(update.state) !== syntaxTree(update.startState);
}

export const workspaceBracketColorization: Extension = [
  ViewPlugin.fromClass(class {
    decorations: DecorationSet;
    constructor(view: EditorView) { this.decorations = buildBracketDecorations(view); }
    update(update: ViewUpdate) {
      // For large files the tree finishes after the viewport settled; the bracket colours must
      // follow when it does, otherwise they stay at the initial depth-0 guess until the next edit.
      if (update.docChanged || update.viewportChanged || syntaxTreeCommitted(update)) {
        this.decorations = buildBracketDecorations(update.view);
      }
    }
  }, { decorations: (plugin) => plugin.decorations }),
  // A theme (not a baseTheme) so the rules are prefixed with the editor's theme class and
  // outrank the single-class syntax-highlight rules that also land on bracket spans.
  EditorView.theme({
    '.gb-bracket-depth-0': { color: `var(${codeCssVariable('constant')})` },
    '.gb-bracket-depth-1': { color: `var(${codeCssVariable('function')})` },
    '.gb-bracket-depth-2': { color: `var(${codeCssVariable('type')})` },
  }),
];

export const workspaceStructureExtensions: Extension = [workspaceIndentGuides, workspaceBracketColorization];

export async function loadWorkspaceLanguage(language: string | null): Promise<Extension | null> {
  if (!language) return null;
  const { languages } = await import('@codemirror/language-data');
  const normalized = language.toLowerCase();
  const description = languages.find((candidate) => (
    candidate.name.toLowerCase() === normalized
    || candidate.alias.some((alias) => alias.toLowerCase() === normalized)
  ));
  return description ? description.load() : null;
}

export async function loadWorkspaceLanguageForPath(path: string): Promise<Extension | null> {
  const { languages } = await import('@codemirror/language-data');
  const fileName = path.replaceAll('\\', '/').split('/').at(-1) ?? path;
  const extension = fileName.includes('.') ? fileName.split('.').at(-1)?.toLowerCase() : null;
  const description = languages.find((candidate) => (
    candidate.filename?.test(fileName)
    || (extension ? candidate.extensions.includes(extension) : false)
  ));
  return description ? description.load() : null;
}
