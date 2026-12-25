import type { ThemeRegistrationRaw } from 'shiki';
import { codeCssVariable, type CodeTokenName } from '@/theme-contract';

/**
 * Chat code blocks consume the same `--gb-code-*` palette as the CodeMirror editor through a
 * Shiki TextMate theme whose colours are CSS variables. Because the variables switch with the
 * active theme and colour scheme, one registration serves both the light and dark slot and
 * switching themes never re-highlights a code block.
 *
 * Scope names follow the TextMate conventions shared by VS Code grammars. Shiki merges rules along
 * the scope path (outer to inner), so a specific rule such as `keyword.operator` overrides the
 * general `keyword` rule without rule ordering mattering.
 */
export const CODE_THEME_NAME = 'gold-band-code';

const token = (name: CodeTokenName) => `var(${codeCssVariable(name)})`;

interface CodeScopeRule {
  readonly scope: string | readonly string[];
  readonly settings: { readonly foreground: string; readonly fontStyle?: 'italic' | 'bold' | 'underline' };
}

export const codeScopeRules: readonly CodeScopeRule[] = [
  { scope: ['comment', 'punctuation.definition.comment'], settings: { foreground: token('comment'), fontStyle: 'italic' } },
  { scope: ['punctuation.definition.string', 'string', 'constant.other.symbol', 'constant.character'], settings: { foreground: token('string') } },
  { scope: 'constant.character.escape', settings: { foreground: token('constant') } },
  {
    scope: 'constant.numeric',
    settings: { foreground: token('number') }},
  {
    scope: [
      'constant.language', 'constant.other', 'constant.character.enum',
      'support.constant', 'variable.other.constant', 'variable.other.enummember',
    ],
    settings: { foreground: token('constant') },
  },
  {
    scope: [
      'keyword', 'storage.type', 'storage.modifier', 'keyword.operator.expression',
      'keyword.operator.new', 'variable.language', 'punctuation.definition.template-expression',
    ],
    settings: { foreground: token('keyword') },
  },
  { scope: 'keyword.control', settings: { foreground: token('controlKeyword') } },
  {
    scope: [
      'entity.name.type', 'entity.name.class', 'entity.name.namespace', 'entity.name.interface',
      'entity.name.enum', 'entity.name.type.module', 'support.type', 'support.class', 'storage.type.generic',
    ],
    settings: { foreground: token('type') },
  },
  {
    scope: [
      'entity.name.function', 'meta.function-call', 'support.function', 'meta.method-call',
      'entity.name.constructor', 'entity.name.function.macro',
    ],
    settings: { foreground: token('function') },
  },
  {
    scope: [
      'variable.other.property', 'variable.parameter', 'meta.object-literal.key',
      'support.type.property-name', 'entity.name.label', 'variable.other.readwrite.alias',
    ],
    settings: { foreground: token('property') },
  },
  // Plain identifiers: the editor foreground token, so a theme can tint variables if it wants to.
  { scope: 'variable', settings: { foreground: token('variable') } },
  { scope: 'entity.name.tag', settings: { foreground: token('tagName') } },
  { scope: ['entity.other.attribute-name', 'meta.attribute.css'], settings: { foreground: token('attributeName') } },
  { scope: 'string.regexp', settings: { foreground: token('regexp') } },
  {
    scope: ['meta.decorator', 'meta.function.decorator', 'punctuation.decorator', 'punctuation.definition.decorator', 'entity.name.function.decorator', 'storage.type.annotation', 'meta.annotation', 'punctuation.definition.annotation'],
    settings: { foreground: token('annotation') },
  },
  {
    scope: ['keyword.operator', 'keyword.operator.accessor', 'punctuation.separator.key-value', 'punctuation.definition.assignment'],
    settings: { foreground: token('operator') },
  },
  {
    scope: ['punctuation', 'punctuation.definition', 'punctuation.terminator', 'punctuation.separator', 'meta.brace', 'meta.paragraph'],
    settings: { foreground: token('punctuation') },
  },
  { scope: ['markup.heading', 'entity.name.section'], settings: { foreground: token('heading'), fontStyle: 'bold' } },
  { scope: ['markup.underline.link', 'string.other.link', 'meta.link', 'constant.other.reference.link'], settings: { foreground: token('link'), fontStyle: 'underline' } },
  { scope: 'invalid', settings: { foreground: token('invalid') } },
];

export function createGoldBandCodeTheme(): ThemeRegistrationRaw {
  return {
    name: CODE_THEME_NAME,
    type: 'dark',
    colors: {
      'editor.foreground': token('variable'),
      'editor.background': 'transparent',
    },
    // VS Code theme JSON: `settings` is the canonical list; Shiki accepts it directly.
    settings: codeScopeRules.map((rule) => ({ scope: [...(Array.isArray(rule.scope) ? rule.scope : [rule.scope])], settings: { ...rule.settings } })),
  };
}
