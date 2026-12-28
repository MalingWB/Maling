/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { Editor } from '@tiptap/react';
import { TooltipProvider } from '@/components/ui/tooltip';
import { RichMarkdownEditor } from '@/components/workspace/files/RichMarkdownEditor';
import { fitCount } from '@/components/workspace/files/rich-markdown/RichMarkdownToolbar';
import '@/i18n';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

// jsdom has neither layout nor ResizeObserver: the toolbar is told how wide its container is.
let containerWidth = 1_200;
beforeEach(() => {
  containerWidth = 1_200;
  vi.stubGlobal('ResizeObserver', class {
    constructor(private callback: ResizeObserverCallback) {}
    observe(target: Element) { this.callback([{ contentRect: { width: containerWidth }, target } as ResizeObserverEntry], this as unknown as ResizeObserver); }
    unobserve() {}
    disconnect() {}
  });
  // jsdom has no layout: ProseMirror's scroll-into-view reads range geometry that only exists in a browser.
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
  Element.prototype.scrollIntoView = () => undefined;
});
afterEach(() => { document.body.replaceChildren(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

async function until(condition: () => boolean, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs;
  while (!condition()) {
    if (Date.now() > deadline) throw new Error('condition not reached');
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
  }
}

async function renderEditor(initial: string) {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const onChange = vi.fn();
  const onSave = vi.fn();
  let editor: Editor | null = null;
  const props = { onChange, onSave, onReady: (instance: Editor | null) => { editor = instance; }, 'aria-label': 'workspace-file-editor' };
  await act(async () => root.render(<TooltipProvider><RichMarkdownEditor {...props} value={initial} /></TooltipProvider>));
  await until(() => editor !== null && !!host.querySelector('.gb-rich-markdown[contenteditable="true"]') && !!host.querySelector('[data-rich-markdown-toolbar="true"]'));
    // Let the ResizeObserver stub deliver the container width.
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
  const instance = () => editor!;
  const select = async (from: number, to: number) => {
    await act(async () => { instance().commands.setTextSelection({ from, to }); });
  };
  const key = async (key: string) => {
    await act(async () => { instance().view.dom.dispatchEvent(new KeyboardEvent('keydown', { key, ctrlKey: true, bubbles: true })); });
  };
  const render = (value: string, resolveImageSrc?: (raw: string) => string | null) => act(async () => root.render(<TooltipProvider><RichMarkdownEditor {...props} value={value} resolveImageSrc={resolveImageSrc} /></TooltipProvider>));
  const content = () => host.querySelector<HTMLElement>('.gb-rich-markdown')!;
  const unmount = () => act(async () => root.unmount());
  return { host, onChange, onSave, render, content, select, key, instance, unmount };
}

const toolbar = (host: HTMLElement, label: string) => Array.from(host.querySelectorAll<HTMLButtonElement>('[data-rich-markdown-toolbar="true"] button'))
  .find((button) => button.getAttribute('aria-label') === label);
const tool = (host: HTMLElement, id: string) => host.querySelector<HTMLElement>(`[data-rich-markdown-toolbar="true"] [data-tool="${id}"]`);

it.each(['2026. 项目总结', '# heading', '- bullet', 'A. Appendix', 'IV) Details'])('saves and reopens literal paragraph text without converting its block type: %s', async (literal) => {
  const { instance, onChange, onSave, content, render, unmount } = await renderEditor('Text\n\n## Section\n\n3. real item\n\nEnd.');
  try {
    const editor = instance();
    await act(async () => { editor.view.dispatch(editor.state.tr.insertText(literal, 1, 5)); });
    const blocks = () => editor.getJSON().content!;
    const before = blocks();
    expect(before.map((node) => node.type)).toEqual(['paragraph', 'heading', 'orderedList', 'paragraph']);
    expect(before[0].content).toEqual([{ type: 'text', text: literal }]);
    await act(async () => { content().dispatchEvent(new FocusEvent('blur')); });
    expect(onSave).toHaveBeenCalled();
    const saved = onChange.mock.lastCall![0];
    await render('different document');
    await render(saved);
    expect(blocks()).toEqual(before);
  } finally { await unmount(); }
});

it.each(['docs/a b(1)100%.png', 'docs/unbalanced)100%20.png'])('reopens the inserted image with its original src: %s', async (src) => {
  const { instance, onChange, render, unmount } = await renderEditor('');
  try {
    await act(async () => { instance().commands.setImage({ src, alt: 'diagram', title: 'v1' }); });
    const saved = onChange.mock.lastCall![0];
    await render('another document');
    await render(saved);
    expect(instance().getJSON().content?.[0].content).toMatchObject([{ type: 'image', attrs: { src, alt: 'diagram', title: 'v1' } }]);
  } finally { await unmount(); }
});

it('changes only image presentation when trust or preview grants change', async () => {
  const remote = 'https://example.invalid/remote.png';
  const source = `![local](local.png) ![remote](${remote})`;
  const { render, content, instance, onChange, unmount } = await renderEditor(source);
  try {
    const editor = instance();
    const doc = editor.state.doc;
    const selection = editor.state.selection;
    expect(content().querySelector('img[src]')).toBeNull();
    await render(source, (raw) => raw === 'local.png' ? 'blob:fixture-first' : null);
    expect([...content().querySelectorAll('img[src]')].map(i => i.getAttribute('src'))).toEqual(['blob:fixture-first']);
    await render(source, (raw) => raw === 'local.png' ? 'blob:fixture-renewed' : remote);
    expect([...content().querySelectorAll('img[src]')].map(i => i.getAttribute('src'))).toEqual(['blob:fixture-renewed', remote]);
    await render(source, () => null);
    expect(content().querySelector('img[src]')).toBeNull();
    expect(instance()).toBe(editor);
    expect(editor.state.doc).toBe(doc);
    expect(editor.state.selection.eq(selection)).toBe(true);
    expect(editor.getMarkdown()).toBe(source);
    expect(onChange).not.toHaveBeenCalled();
  } finally { await unmount(); }
});

it('renders Markdown as an editable document and emits Markdown for keyboard formatting', async () => {
  const { host, onChange, onSave, content, select, key, unmount } = await renderEditor('# Title\n\nHello world\n');
  try {
    expect(content().querySelector('h1')?.textContent).toBe('Title');
    expect(content().querySelector('p')?.textContent).toBe('Hello world');
    // ProseMirror positions: the heading node is 0..6, the paragraph node opens at 7, its text at 8.
    await select(8 + 6, 8 + 11);
    await key('b');
    expect(onChange).toHaveBeenCalled();
    expect(onChange.mock.calls.at(-1)![0]).toBe('# Title\n\nHello **world**');
    expect(content().querySelector('p strong')?.textContent).toBe('world');

    await act(async () => { content().dispatchEvent(new FocusEvent('blur')); });
    expect(onSave).toHaveBeenCalled();
  } finally {
    await unmount();
  }
});

it('applies toolbar formatting, lists, a code block and a table through the document commands', async () => {
  const { host, onChange, content, select, unmount } = await renderEditor('plain text\n');
  try {
    // The paragraph opens at 0; its text starts at 1.
    await select(1, 6);
    await act(async () => { toolbar(host, '加粗')!.click(); });
    expect(onChange.mock.calls.at(-1)![0]).toBe('**plain** text');

    await act(async () => { toolbar(host, '任务列表')!.click(); });
    expect(onChange.mock.calls.at(-1)![0]).toMatch(/^- \[ \] \*\*plain\*\* text\n+$/);

    // A code block is defining: Tiptap lifts it out of the list, as in every Tiptap editor.
    await act(async () => { toolbar(host, '代码块')!.click(); });
    expect(onChange.mock.calls.at(-1)![0]).toMatch(/^```\nplain text\n```\n*$/);

    await act(async () => { toolbar(host, '表格')!.click(); });
    expect(onChange.mock.calls.at(-1)![0]).toContain('|');
    expect(content().querySelector('table')).not.toBeNull();
  } finally {
    await unmount();
  }
});

it('picks heading levels from a dropdown instead of cycling, with the current level checked', async () => {
  const { host, onChange, content, select, unmount } = await renderEditor('plain text\n');
  try {
    const trigger = tool(host, 'heading') as HTMLButtonElement;
    expect(trigger.getAttribute('aria-label')).toContain('正文');
    await act(async () => { trigger.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })); });
    await until(() => !!document.querySelector('[data-heading-level="2"]'));
    expect(Array.from(document.querySelectorAll('[data-heading-level]')).map((item) => item.getAttribute('data-heading-level'))).toEqual(['0', '1', '2', '3', '4', '5', '6']);
    expect(document.querySelector('[data-heading-level="0"]')?.getAttribute('data-state')).toBe('checked');
    await act(async () => { (document.querySelector('[data-heading-level="2"]') as HTMLElement).click(); });
    expect(onChange.mock.calls.at(-1)![0]).toMatch(/^## plain text\n*$/);
    expect(content().querySelector('h2')?.textContent).toBe('plain text');
    expect(tool(host, 'heading')?.getAttribute('aria-label')).toContain('2 级标题');
    // Back to a paragraph from the same menu.
    await act(async () => { (tool(host, 'heading') as HTMLButtonElement).dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })); });
    await until(() => !!document.querySelector('[data-heading-level="0"]'));
    await act(async () => { (document.querySelector('[data-heading-level="0"]') as HTMLElement).click(); });
    expect(onChange.mock.calls.at(-1)![0]).toMatch(/^plain text\n*$/);
  } finally {
    await unmount();
  }
});

it('keeps the toolbar on one row: tools that do not fit move, in order, into the 更多 menu', async () => {
  containerWidth = 300;
  const { host, onChange, unmount } = await renderEditor('text\n');
  try {
    const bar = host.querySelector('[data-rich-markdown-toolbar="true"]') as HTMLElement;
    // 300 px fits the heading picker, separator and the first mark tools only.
    expect(tool(host, 'bold')).not.toBeNull();
    expect(tool(host, 'table')).toBeNull();
    expect(tool(host, 'more')).not.toBeNull();
    await act(async () => { (tool(host, 'more') as HTMLButtonElement).dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })); });
    await until(() => !!document.querySelector('[role="menuitem"][data-tool="table"]'));
    const overflowIds = Array.from(document.querySelectorAll('[role="menuitem"][data-tool]')).map((item) => item.getAttribute('data-tool'));
    expect(overflowIds.indexOf('table')).toBeGreaterThan(overflowIds.indexOf('link'));
    expect(overflowIds.indexOf('clear')).toBe(overflowIds.length - 1);
    await act(async () => { (document.querySelector('[role="menuitem"][data-tool="table"]') as HTMLElement).click(); });
    expect(onChange.mock.calls.at(-1)![0]).toContain('|');
    expect(bar.offsetHeight).toBeLessThanOrEqual(40);
  } finally {
    await unmount();
  }
});

it('computes how many tools fit from the container width', () => {
  // Geometry: padding 16 + heading 60 + separator 9 = 85 base; 30 per tool; 9 between groups.
  // Five groups → four separators; the exact fit is 85 + 18 × 30 + 4 × 9 = 661.
  const groups = [0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 4];
  expect(fitCount(661, groups)).toBe(groups.length);
  expect(fitCount(662, groups)).toBe(groups.length);
  // Overflow reserves base + separator + 更多 (124), then counts greedily: 16 tools end at 631,
  // the seventeenth would reach 661.
  expect(fitCount(660, groups)).toBe(16);
  expect(fitCount(631, groups)).toBe(16);
  expect(fitCount(175, groups)).toBe(1);
  expect(fitCount(184, groups)).toBe(2);
  // Unmeasured containers show everything; the first measurement corrects it.
  expect(fitCount(0, groups)).toBe(groups.length);
});

it('applies external content from the store but never re-applies its own output', async () => {
  const { host, onChange, render, select, key, unmount } = await renderEditor('one\n');
  try {
    await select(1, 4);
    await key('i');
    const emitted = onChange.mock.calls.at(-1)![0];
    expect(emitted).toBe('*one*');
    // Echoing the editor's own markdown back is a no-op (no extra change event).
    const calls = onChange.mock.calls.length;
    await render(emitted);
    expect(onChange.mock.calls.length).toBe(calls);
    // A reload from disk replaces the document.
    await render('# Fresh\n\nfrom disk\n');
    expect(host.textContent).toContain('from disk');
  } finally {
    await unmount();
  }
});

it('shows HTML and front matter as the source text they are and writes them back verbatim', async () => {
  const { onChange, content, select, key, instance, unmount } = await renderEditor('---\ntitle: Notes\n---\n\n<div align="center">\n\n# Title\n\n</div>\n\nPress <kbd>Ctrl</kbd> and a line<br>break.\n');
  try {
    expect(content().querySelector('pre[data-raw="front-matter"]')?.textContent).toBe('---\ntitle: Notes\n---');
    expect(Array.from(content().querySelectorAll('pre[data-raw="html"]')).map((node) => node.textContent)).toEqual(['<div align="center">', '</div>']);
    expect(Array.from(content().querySelectorAll('code[data-raw="html"]')).map((node) => node.textContent)).toEqual(['<kbd>', '</kbd>', '<br>']);
    // The raw nodes sit around the text like any inline atom; the text itself edits normally.
    let at = -1;
    instance().state.doc.descendants((node, pos) => { if (at < 0 && node.isText && node.text === 'Ctrl') at = pos; });
    await select(at, at + 4);
    await key('b');
    expect(onChange.mock.calls.at(-1)![0]).toBe('---\ntitle: Notes\n---\n\n<div align="center">\n\n# Title\n\n</div>\n\nPress <kbd>**Ctrl**</kbd> and a line<br>break.');
  } finally {
    await unmount();
  }
});

it('shows the entities the source used as their characters and writes them back as entities', async () => {
  const { host, onChange, content, select, key, unmount } = await renderEditor('Gap&nbsp;here and &copy; 2026\n');
  try {
    // The non-breaking space is a character in the document; the copyright sign stays text for the codec.
    expect(content().textContent).toContain('Gap\u00a0here and &copy; 2026');
    // The paragraph opens at 0; "Gap" is 1..4, the non-breaking space 4..5, so "here" is 5..9.
    await select(5, 9);
    await key('i');
    expect(onChange.mock.calls.at(-1)![0]).toBe('Gap&nbsp;*here* and &copy; 2026');
    expect(host.querySelector('.gb-rich-markdown em')?.textContent).toBe('here');
  } finally {
    await unmount();
  }
});
