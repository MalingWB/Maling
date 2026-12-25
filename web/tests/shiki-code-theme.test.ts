import { describe, expect, it } from 'vitest';
import { createHighlighterCore } from 'shiki/core';
// The production bundle (shiki/bundle/web) runs the Oniguruma WASM engine; use the same inlined
// binary here so the contract test exercises the engine users actually get.
import { createOnigurumaEngine } from 'shiki/engine/oniguruma';
import getWasmInstance from '@shikijs/engine-oniguruma/wasm-inlined';
import css from 'shiki/langs/css.mjs';
import markdown from 'shiki/langs/markdown.mjs';
import python from 'shiki/langs/python.mjs';
import typescript from 'shiki/langs/typescript.mjs';
import { CODE_HIGHLIGHT_THEMES, createWasmCodePlugin } from '@/lib/streamdown-wasm-code';
import { CODE_THEME_NAME, codeScopeRules, createGoldBandCodeTheme } from '@/lib/shiki-code-theme';
import { CODE_TOKEN_NAMES, codeCssVariable } from '@/theme-contract';

const variable = (name: (typeof CODE_TOKEN_NAMES)[number]) => `var(${codeCssVariable(name)})`;

describe('Gold Band Shiki code theme', () => {
  it('routes every palette token through at least one TextMate scope rule', () => {
    const referenced = new Set(codeScopeRules.map((rule) => rule.settings.foreground));
    expect([...referenced].toSorted()).toEqual(CODE_TOKEN_NAMES.map(variable).toSorted());
    for (const rule of codeScopeRules) expect(rule.settings.foreground).toMatch(/^var\(--gb-code-[a-z-]+\)$/u);
    expect(createGoldBandCodeTheme().name).toBe(CODE_THEME_NAME);
    expect(createGoldBandCodeTheme().colors?.['editor.background']).toBe('transparent');
  });

  it('uses the same CSS-variable theme for the light and dark Streamdown slots', () => {
    expect(CODE_HIGHLIGHT_THEMES).toEqual([CODE_THEME_NAME, CODE_THEME_NAME]);
    expect(createWasmCodePlugin().getThemes()).toEqual([CODE_THEME_NAME, CODE_THEME_NAME]);
  });
});

describe('Gold Band Shiki code theme against real grammars', async () => {
  const highlighter = await createHighlighterCore({
    themes: [createGoldBandCodeTheme()],
    langs: [typescript, css, python, markdown],
    engine: createOnigurumaEngine(getWasmInstance),
  });

  function colorsOf(code: string, lang: 'typescript' | 'css' | 'python' | 'markdown'): Map<string, string[]> {
    const result = new Map<string, string[]>();
    for (const line of highlighter.codeToTokens(code, { lang, theme: CODE_THEME_NAME }).tokens) {
      for (const token of line) {
        const key = token.content;
        result.set(key, [...(result.get(key) ?? []), token.color ?? '']);
      }
    }
    return result;
  }

  it('colours TypeScript keywords, control flow, strings, numbers, types and calls from the palette', () => {
    const colors = colorsOf('const answer: string = "hi";\nif (answer) { call(1); }', 'typescript');
    expect(colors.get('const')).toEqual([variable('keyword')]);
    expect(colors.get('if')).toEqual([variable('controlKeyword')]);
    expect(colors.get('"hi"')).toEqual([variable('string')]);
    expect(colors.get('1')).toEqual([variable('number')]);
    expect(colors.get('string')).toContain(variable('type'));
    expect(colors.get('call')).toContain(variable('function'));
    expect(colors.get('{')).toContain(variable('punctuation'));
  });

  it('colours CSS selectors, properties and values from the palette', () => {
    const colors = colorsOf('.card { color: red; }', 'css');
    expect(colors.get('color')).toContain(variable('property'));
    expect(colors.get('red')).toContain(variable('constant'));
  });

  it('colours Python decorators and constants from the palette', () => {
    const colors = colorsOf('@dataclass\nclass Foo:\n    x = None\n', 'python');
    expect(colors.get('dataclass') ?? colors.get('@dataclass')).toContain(variable('annotation'));
    expect(colors.get('None')).toEqual([variable('constant')]);
    expect(colors.get('class')).toEqual([variable('keyword')]);
  });

  it('colours Markdown headings and links from the palette', () => {
    const colors = colorsOf('# Title\n\n[text](https://example.com)', 'markdown');
    expect(colors.get(' Title')).toContain(variable('heading'));
    expect(colors.get('text')).toContain(variable('link'));
  });
});
