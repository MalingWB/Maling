// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { ensureSyntaxTree, forceParsing, syntaxTree, syntaxTreeAvailable } from '@codemirror/language';
import { EditorState } from '@codemirror/state';
import { EditorView } from '@codemirror/view';
import { describe, expect, it } from 'vitest';
import {
  bracketDepthAt,
  codeHighlightRules,
  unusedCodeTokens,
  workspaceBracketColorization,
} from '@/components/workspace/files/editor-extensions';
import { CODE_TOKEN_NAMES, codeCssVariable } from '@/theme-contract';

const generatedThemeCss = readFileSync(path.resolve(__dirname, '../src/themes/generated/builtin-themes.css'), 'utf8');

// The JavaScript grammar loads and parses within a time budget, and its chunked parse worker only
// advances on timers; under the full suite's CPU contention that can take tens of seconds, so the
// parsing tests carry a deadline of their own rather than the default 5 s.

describe('workspace code highlight palette mapping', () => {
  it('routes every palette token through at least one lezer rule and nothing else', () => {
    expect(unusedCodeTokens()).toEqual([]);
    const routed = new Set(codeHighlightRules.map((rule) => rule.token));
    expect([...routed].toSorted()).toEqual([...CODE_TOKEN_NAMES].toSorted());
  });

  it('only references palette variables that every theme scheme defines', () => {
    const defined = new Set(Array.from(generatedThemeCss.matchAll(/(--gb-code-[a-z-]+):/gu), (match) => match[1]));
    expect([...defined].toSorted()).toEqual(CODE_TOKEN_NAMES.map(codeCssVariable).toSorted());
    for (const rule of codeHighlightRules) expect(defined.has(codeCssVariable(rule.token)), `${rule.token}`).toBe(true);
  });

  it('gives comments italic, headings bold and links underline without touching other tokens', () => {
    const styles = new Map(codeHighlightRules.filter((rule) => rule.italic || rule.bold || rule.underline).map((rule) => [rule.token, rule]));
    expect(styles.get('comment')?.italic).toBe(true);
    expect(styles.get('heading')?.bold).toBe(true);
    expect(styles.get('link')?.underline).toBe(true);
    expect(styles.has('keyword')).toBe(false);
  });
});

describe('bracket nesting depth from the syntax tree', () => {
  const source = 'function wrap(a) {\n  return [a, (b) => ({ a, b })];\n}\nconst text = "not a bracket: (";\n';

  async function stateWithJavaScript() {
    const { languages } = await import('@codemirror/language-data');
    const description = languages.find((candidate) => candidate.name === 'JavaScript');
    if (!description) throw new Error('JavaScript grammar missing');
    const state = EditorState.create({ doc: source, extensions: await description.load() });
    // Lezer parses within a time budget; under CPU contention a single request can still come
    // back short, so keep asking until the tree covers the whole document (bounded by a hard cap).
    const deadline = Date.now() + 60_000;
    while (syntaxTree(state).length < state.doc.length && Date.now() < deadline) {
      ensureSyntaxTree(state, state.doc.length, 1_000);
      await new Promise((resolve) => setTimeout(resolve, 25));
    }
    if (syntaxTree(state).length < state.doc.length) throw new Error('JavaScript grammar did not finish parsing within 60 s');
    return state;
  }

  function positionOf(state: EditorState, needle: string, occurrence = 0): number {
    let index = -1;
    for (let count = 0; count <= occurrence; count += 1) index = state.doc.toString().indexOf(needle, index + 1);
    if (index < 0) throw new Error(`missing ${needle}`);
    return index;
  }

  it('gives both halves of a pair the same depth and nests deeper pairs further down', async () => {
    const state = await stateWithJavaScript();
    const openParen = positionOf(state, '(a)');
    const closeParen = positionOf(state, '(a)') + 2;
    expect(bracketDepthAt(state, openParen)).toBe(bracketDepthAt(state, closeParen));

    const arrayOpen = positionOf(state, '[a,');
    const arrayClose = positionOf(state, '})];') + 2;
    expect(bracketDepthAt(state, arrayOpen)).toBe(bracketDepthAt(state, arrayClose));
    expect(bracketDepthAt(state, arrayOpen)).toBeGreaterThan(bracketDepthAt(state, openParen));

    const objectOpen = positionOf(state, '({') + 1;
    const objectClose = positionOf(state, '})];');
    expect(bracketDepthAt(state, objectOpen)).toBe(bracketDepthAt(state, objectClose));
    expect(bracketDepthAt(state, objectOpen)).toBeGreaterThan(bracketDepthAt(state, arrayOpen));
  }, 90_000);

  it('leaves brackets inside string literals uncoloured', async () => {
    const state = await stateWithJavaScript();
    expect(bracketDepthAt(state, positionOf(state, ': ('))).toBe(-1);
  }, 90_000);

  it('falls back to depth zero for brackets without a grammar', () => {
    const state = EditorState.create({ doc: 'plain (text) [here]' });
    expect(bracketDepthAt(state, 6)).toBe(0);
    expect(bracketDepthAt(state, 13)).toBe(0);
  });
});

describe('bracket colourization in a mounted editor', () => {
  // Twenty long comment lines keep the nested brackets inside the jsdom viewport (~46 lines) but
  // beyond the parse horizon at mount (the first ~3000 characters), so their depth is only known
  // once the background parse commits — after the viewport has already settled.
  const padding = `${`// ${'x'.repeat(190)}`}\n`.repeat(20);
  const source = `${padding}function wrap(a) {\n  return [a, (b) => ({ a, b })];\n}\n`;

  function bracketClasses(parent: HTMLElement): string[] {
    return Array.from(parent.querySelectorAll('[class*="gb-bracket-depth-"]')).map((node) => node.className.match(/gb-bracket-depth-\d/u)![0]);
  }

  it('recolors brackets when a background parse commits after the viewport settled', async () => {
    const { languages } = await import('@codemirror/language-data');
    const description = languages.find((candidate) => candidate.name === 'JavaScript');
    if (!description) throw new Error('JavaScript grammar missing');
    const parent = document.createElement('div');
    document.body.append(parent);
    const view = new EditorView({
      state: EditorState.create({ doc: source, extensions: [await description.load(), workspaceBracketColorization] }),
      parent,
    });
    try {
      const brackets = Array.from(source.slice(padding.length).matchAll(/[(){}[\]]/gu), (match) => padding.length + match.index!);
      expect(brackets).toHaveLength(12);
      expect(syntaxTree(view.state).length).toBeLessThan(brackets[0]);
      // Unparsed brackets are not nested in anything the tree knows about, so they start at depth 0.
      expect(bracketClasses(parent)).toEqual(brackets.map(() => 'gb-bracket-depth-0'));

      // The parse worker publishes progress through `Language.setState`; `forceParsing` is the
      // public way to drive the same commit without waiting for an idle callback.
      const deadline = Date.now() + 20_000;
      while (!syntaxTreeAvailable(view.state, source.length) && Date.now() < deadline) {
        forceParsing(view, source.length, 1_000);
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
      expect(syntaxTreeAvailable(view.state, source.length)).toBe(true);

      // Every visible bracket must now carry the class of its tree-derived depth.
      const expected = brackets.map((index) => `gb-bracket-depth-${bracketDepthAt(view.state, index) % 3}`);
      expect(expected).not.toEqual(brackets.map(() => 'gb-bracket-depth-0'));
      expect(bracketClasses(parent)).toEqual(expected);
    } finally {
      view.destroy();
      parent.remove();
    }
  }, 90_000);
});
