/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { EditorState } from '@codemirror/state';
import { EditorView } from '@codemirror/view';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ReadonlyUnifiedDiff } from '@/components/workspace/files/ReadonlyUnifiedDiff';

let cleanup = async () => {};
afterEach(async () => {
  await cleanup();
  window.getSelection()?.removeAllRanges();
  vi.unstubAllGlobals();
});

async function mountDiff(before: string, after: string) {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  cleanup = async () => {
    await act(async () => root.unmount());
    host.remove();
  };
  let view!: EditorView;
  await act(async () => root.render(
    <ReadonlyUnifiedDiff
      comparison={{ path: 'a.txt', before: { content: before }, after: { content: after } } as never}
      ariaLabel="diff"
      onCreateEditor={created => { view = created; }}
    />,
  ));
  return view;
}

function textAt(element: Element, offset: number): [Node, number] {
  const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const length = node.textContent!.length;
    if (offset <= length) return [node, offset];
    offset -= length;
  }
  throw Error('Selection offset outside the rendered line');
}

function select(start: Element, from: number, end: Element, to: number) {
  const range = document.createRange();
  range.setStart(...textAt(start, from));
  range.setEnd(...textAt(end, to));
  window.getSelection()!.removeAllRanges();
  window.getSelection()!.addRange(range);
}

function keyboardCopy(view: EditorView) {
  const setData = vi.fn();
  const event = new Event('copy', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', { value: { setData } });
  view.scrollDOM.dispatchEvent(event);
  return setData;
}

async function openMenu(view: EditorView, action: 'copySelection' | 'copySelectedOriginal' = 'copySelection') {
  await act(async () => view.contentDOM.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, button: 2 })));
  return Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]'))
    .find(item => item.textContent === `turnFiles.${action}`)!;
}

async function menuCopy(view: EditorView, action: 'copySelection' | 'copySelectedOriginal') {
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal('navigator', Object.create(navigator, { clipboard: { value: { writeText } } }));
  const item = await openMenu(view, action);
  expect(item.hasAttribute('data-disabled')).toBe(false);
  window.getSelection()?.removeAllRanges();
  await act(async () => item.click());
  return writeText;
}

describe('read-only unified diff selection', () => {
  it('lets the browser focus the pressed line and start its native character selection', async () => {
    const view = await mountDiff('old word', 'new word');
    const editorPress = vi.fn();
    view.contentDOM.addEventListener('mousedown', editorPress);
    for (const line of view.contentDOM.querySelectorAll('.cm-line, .cm-deletedLine')) {
      const press = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 });
      line.dispatchEvent(press);
      expect(line.getAttribute('tabindex')).toBe('-1');
      expect(press.defaultPrevented).toBe(false);
    }
    expect(editorPress).not.toHaveBeenCalled();
  });

  it.each([
    ['unchanged code', 'old word\nkeep words', 'new word\nkeep words', '.cm-line:last-child', 'eep', 'eep'],
    ['added code', '', 'added word', '.cm-line', 'dde', '@@ -0,0 +1 @@\n+added word'],
    ['modified code', 'old word', 'new word', '.cm-line', 'ew ', '@@ -1 +1 @@\n-old word\n+new word'],
    ['deleted code', 'first removed line', '', '.cm-deletedLine', 'irs', '@@ -1 +0,0 @@\n-first removed line'],
  ])('preserves both clipboard formats for %s', async (_, before, after, selector, original, preferred) => {
    const view = await mountDiff(before, after);
    const line = view.contentDOM.querySelector(selector)!;
    select(line, 1, line, 4);
    expect(keyboardCopy(view)).toHaveBeenCalledExactlyOnceWith('text/plain', preferred);
    expect(await menuCopy(view, 'copySelectedOriginal')).toHaveBeenCalledExactlyOnceWith(original);
    expect(view.state.facet(EditorState.readOnly)).toBe(true);
    expect(view.state.facet(EditorView.editable)).toBe(false);
  });

  it('copies the deletion hunk through both default actions even when the B document is empty', async () => {
    const view = await mountDiff('first removed line\nsecond removed line', '');
    const [first, second] = Array.from(view.contentDOM.querySelectorAll('.cm-deletedLine'));
    select(first!, 6, second!, 6);
    const expected = '@@ -1,2 +0,0 @@\n-first removed line\n-second removed line';
    expect(keyboardCopy(view)).toHaveBeenCalledExactlyOnceWith('text/plain', expected);
    expect(await menuCopy(view, 'copySelection')).toHaveBeenCalledExactlyOnceWith(expected);
  });

  it('retains visible line breaks when a selection crosses deleted and replacement code', async () => {
    const view = await mountDiff('old word', 'new word');
    select(view.contentDOM.querySelector('.cm-deletedLine')!, 4, view.contentDOM.querySelector('.cm-line')!, 3);
    expect(keyboardCopy(view)).toHaveBeenCalledExactlyOnceWith('text/plain', '@@ -1 +1 @@\n-old word\n+new word');
    expect(await menuCopy(view, 'copySelectedOriginal')).toHaveBeenCalledExactlyOnceWith('word\nnew');
  });

  it.each(['empty', 'outside'])('disables copy for a selection that is %s', async kind => {
    const view = await mountDiff('old', 'new');
    const outside = document.createElement('span');
    if (kind === 'outside') {
      outside.textContent = 'outside';
      document.body.append(outside);
      select(outside, 0, outside, 2);
    }
    expect(keyboardCopy(view)).not.toHaveBeenCalled();
    expect((await openMenu(view)).hasAttribute('data-disabled')).toBe(true);
    expect(document.querySelectorAll('[role="menuitem"][data-disabled]')).toHaveLength(2);
    outside.remove();
  });
});
