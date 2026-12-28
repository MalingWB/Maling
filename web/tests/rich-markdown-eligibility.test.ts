import { describe, expect, it, vi } from 'vitest';
import TaskList from '@tiptap/extension-task-list';
import {
  markdownRoundTrips,
  rendersAlike,
  restoreUndecodedEntities,
  richMarkdownEligibility,
} from '@/components/workspace/files/rich-markdown/round-trip';
import { RICH_MARKDOWN_MAX_BYTES, utf8ByteLength } from '@/components/workspace/files/rich-markdown/limits';

const prose = `# Release notes

The **second** iteration ships _inline_ emphasis, ~~strike~~ and \`code\`.

## Changes

- bullet with [a link](https://example.com/docs "title")
- another bullet
  1. nested ordered
  2. second item

- [x] done task
- [ ] open task

> A quote spanning
> two lines.

| Column | Value |
| ------ | ----- |
| a      | 1     |
| b      | 2     |

\`\`\`ts
const answer: number = 42;
console.log(answer);
\`\`\`

![Diagram](docs/overview.png)

---

Final paragraph with hard
break and 中文文本、日本語のテキスト.
`;

describe('rich Markdown eligibility', () => {
  it('measures UTF-8 bytes and rejects oversized documents before any parsing', () => {
    expect(utf8ByteLength('abc')).toBe(3);
    expect(utf8ByteLength('中文')).toBe(6);
    const huge = 'x'.repeat(RICH_MARKDOWN_MAX_BYTES + 1);
    expect(richMarkdownEligibility(huge)).toEqual({ eligible: false, reason: 'size' });
  });

  it('does not invoke the full task-list tokenizer on ordinary prose, but preserves nested checkboxes', () => {
    const probe = vi.spyOn(TaskList.config.markdownTokenizer!, 'tokenize');
    try {
      expect(markdownRoundTrips('Field notes.\n\n_field2 is a project date.')).toBe(true);
      expect(probe).not.toHaveBeenCalled();
      expect(markdownRoundTrips('- [x] outer\n  - [ ] nested\n\nParagraph after.')).toBe(true);
      expect(probe).toHaveBeenCalled();
    } finally { probe.mockRestore(); }
  });

  it('accepts the everyday Markdown vocabulary because it round-trips byte for byte', () => {
    expect(markdownRoundTrips(prose)).toBe(true);
    expect(richMarkdownEligibility(prose)).toEqual({ eligible: true, reason: null });
    expect(markdownRoundTrips('')).toBe(true);
  });

  it('lets the parser distinguish emphasis spelling from literal underscores, hard breaks and verbatim code', () => {
    expect(rendersAlike('a\n\n\nb\n', 'a\n\nb')).toBe(true);
    expect(rendersAlike('_a_ and __b__', '*a* and **b**')).toBe(true);
    expect(rendersAlike('___both___', '***both***')).toBe(true);
    expect(rendersAlike('_a_', '**a**')).toBe(false);
    expect(rendersAlike('`_a_`', '`*a*`')).toBe(false);
    expect(rendersAlike('a  \nb', 'a\nb')).toBe(false);
    expect(rendersAlike('```\na  \n```', '```\na\n```')).toBe(false);
    expect(richMarkdownEligibility('unresolved[^note]')).toEqual({ eligible: false, reason: 'not-lossless' });
    expect(markdownRoundTrips('```\n[^literal]\n```')).toBe(true);
  });

  it('keeps HTML, front matter, comments and linked images verbatim instead of refusing them', () => {
    const raw = [
      '<div align="center">\n\n# Title\n\n</div>\n',
      '<img src="web/public/logo.svg" alt="Gold Band" width="128" />\n\ntext\n',
      '[![GitHub Stars](https://img.shields.io/stars/x)](https://github.com/x/y/stargazers)\n![second](b.png)\n![third](c.png)\n',
      '---\ntitle: Front matter\n---\n\n# Body\n',
      'Press <kbd>Ctrl</kbd>+<kbd>C</kbd> and a line<br>break\n',
      '<!-- a comment -->\n\ntext\n',
      '<details>\n<summary>More</summary>\n\ncontent\n\n</details>\n',
      '# <img src="x.png" alt="logo">\n',
      '> <div align="center">\n>\n> quoted\n',
      '**`bold code`** and [linked `code`](https://example.com)\n',
    ];
    for (const source of raw) expect(markdownRoundTrips(source), source).toBe(true);
  });

  it('accepts the reformatting a rich editor applies when the rendering stays the same', () => {
    const reformatted = [
      'Title\n=====\n\ntext\n',
      '- a\n- b\n\n  1. nested\n\n     2. deeper\n',
      '|a|b|\n|:-|-:|\n|1|2|\n',
      'Visit https://example.com or <https://example.com> or <a@b.com>.\n',
      '- a\n\n- b\n',
      '#### h4\n##### h5\n',
      '> quote\nlazy\n',
      'a < b and c > d\n',
      'Copyright &#169; 2026 &copy; &nbsp; &rarr;\n',
      'line one\\\nline two\n',
    ];
    for (const source of reformatted) expect(markdownRoundTrips(source), source).toBe(true);
  });

  it('withholds the rich editor from anything that would not render the same after editing', () => {
    const unsupported = [
      // Link reference and footnote definitions are consumed by the parser and would be dropped.
      'A reference [link][ref].\n\n[ref]: https://example.com "Title"\n',
      '![alt][img]\n\n[img]: x.png\n',
      'Text with a footnote.[^note]\n\n[^note]: The note text that a serializer would drop.\n',
      // A link around an image with text cannot be one link in the editor's model.
      '[text ![i](i.png) more](https://example.com)\n',
    ];
    for (const source of unsupported) {
      expect(markdownRoundTrips(source), source).toBe(false);
      expect(richMarkdownEligibility(source)).toEqual({ eligible: false, reason: 'not-lossless' });
    }
  });

  it('compares renderings, not bytes: layout is free to change, meaning is not', () => {
    expect(rendersAlike('- a\n- b', '- a\n\n- b')).toBe(true);
    expect(rendersAlike('# Title', 'Title\n====')).toBe(true);
    expect(rendersAlike('| a |\n| - |\n| 1 |', '|a|\n|-|\n|1|')).toBe(true);
    expect(rendersAlike('`x` ', '`x`')).toBe(true);
    // Paragraphs, links, lists and code are meaning.
    expect(rendersAlike('a\n\nb', 'a\nb')).toBe(false);
    expect(rendersAlike('[x](https://a)', '[x](https://b)')).toBe(false);
    expect(rendersAlike('- a\n* b', '- a\n\n- b')).toBe(false);
    expect(rendersAlike('```\na\n```', '```\nb\n```')).toBe(false);
    expect(rendersAlike('a&nbsp;b', 'a &amp;nbsp; b')).toBe(false);
  });

  it('writes back the named entities the parser leaves as text, and only those the source used', () => {
    expect(restoreUndecodedEntities('a&amp;nbsp;b &amp;copy; &amp; c', 'a&nbsp;b &copy; &amp; c')).toBe('a&nbsp;b &copy; &amp; c');
    // An entity typed in the editor that the source never had stays escaped, as typed.
    expect(restoreUndecodedEntities('typed &amp;lt; here', 'plain')).toBe('typed &amp;lt; here');
    expect(restoreUndecodedEntities('no entities', 'none')).toBe('no entities');
  });

  it('keeps text the schema has no node for verbatim, because it is just text in both directions', () => {
    expect(markdownRoundTrips('Term\n: definition list entry\n')).toBe(true);
    expect(markdownRoundTrips('Price is $5 and $x^2$ stays literal.\n')).toBe(true);
    expect(markdownRoundTrips('```\nconst a_b_c = 1;\n```')).toBe(true);
  });

  it('never throws on pathological input', () => {
    expect(typeof markdownRoundTrips('['.repeat(5000))).toBe('boolean');
    expect(typeof markdownRoundTrips('<'.repeat(2000))).toBe('boolean');
  });
});
