/** @vitest-environment jsdom */
import { expect, it } from 'vitest';
import { forwardRowInsetContextMenu } from '@/components/workspace/files/WorkspaceFileTree';

type Handler = typeof forwardRowInsetContextMenu;

function tree() {
  const row = document.createElement('div');
  row.setAttribute('role', 'treeitem');
  row.innerHTML = '<div data-tree-entry-content="true"><span class="name">README.md</span></div>';
  document.body.replaceChildren(row);
  return { row, entry: row.querySelector<HTMLElement>('[data-tree-entry-content]')!, name: row.querySelector<HTMLElement>('.name')! };
}

const contextmenu = (target: Element) => {
  const event = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, button: 2, clientX: 40, clientY: 12 });
  target.dispatchEvent(event);
  return event;
};

it('hands a right-click in the virtualizer inset around a row to that row’s own menu', () => {
  const { row, entry } = tree();
  const received: MouseEvent[] = [];
  entry.addEventListener('contextmenu', (event) => received.push(event as MouseEvent));
  const original = contextmenu(row);
  forwardRowInsetContextMenu(original as unknown as Parameters<Handler>[0]);
  expect(original.defaultPrevented).toBe(true);
  expect(received).toHaveLength(1);
  expect(received[0].clientX).toBe(40);
  expect(received[0].clientY).toBe(12);
});

it('leaves a right-click on the row content alone so its menu opens through the normal handler', () => {
  const { name, entry } = tree();
  const received: MouseEvent[] = [];
  entry.addEventListener('contextmenu', (event) => received.push(event as MouseEvent));
  const original = contextmenu(name);
  forwardRowInsetContextMenu(original as unknown as Parameters<Handler>[0]);
  expect(original.defaultPrevented).toBe(false);
  // Only the event that bubbled from the name; nothing was re-dispatched.
  expect(received).toHaveLength(1);
  expect(received[0]).toBe(original);
});

it('ignores a right-click outside every row, which is the tree’s blank area', () => {
  const blank = Object.assign(document.createElement('div'), { className: 'blank' });
  document.body.replaceChildren(blank);
  const original = contextmenu(blank);
  forwardRowInsetContextMenu(original as unknown as Parameters<Handler>[0]);
  expect(original.defaultPrevented).toBe(false);
});
