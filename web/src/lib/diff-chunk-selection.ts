import { getChunks, getOriginalDoc } from '@codemirror/merge';
import { EditorView, ViewPlugin } from '@codemirror/view';
import { formatDiffSelection } from '@/lib/diff-quote';

function contentRange(view: EditorView): Range | null {
  const selection = view.dom.ownerDocument.getSelection();
  if (!selection || selection.isCollapsed || !selection.rangeCount) return null;
  const range = selection.getRangeAt(0);
  return view.contentDOM.contains(range.commonAncestorContainer) ? range : null;
}

/** Deleted lines are widgets outside the B document. Read both sides in their displayed order. */
function selectedDiffCopyText(view: EditorView, selection: Range): string | null {
  const text: string[] = [];
  for (const line of view.contentDOM.querySelectorAll('.cm-line, .cm-deletedLine')) {
    if (!selection.intersectsNode(line)) continue;
    const part = view.dom.ownerDocument.createRange();
    part.selectNodeContents(line);
    if (line.contains(selection.startContainer)) part.setStart(selection.startContainer, selection.startOffset);
    if (line.contains(selection.endContainer)) part.setEnd(selection.endContainer, selection.endOffset);
    text.push(part.toString());
  }
  return text.join('\n') || null;
}

/** Snapshot the menu's two clipboard payloads before the menu takes focus. */
export function diffClipboardSelection(view: EditorView) {
  const range = contentRange(view);
  if (!range) return null;
  const text = selectedDiffCopyText(view, range);
  if (text === null) return null;
  const fragment = diffSelectionFragment(view, range, { requireChange: true });
  return { original: text, preferred: fragment?.text ?? text };
}

export const unifiedDiffSelection = ViewPlugin.define(view => {
  // The B document has no caret positions inside a deletion. Let the browser select across
  // rendered lines, keeping focus on the pressed line so CodeMirror cannot replace that range.
  const press = (event: MouseEvent) => {
    if (event.button !== 0 || !(event.target instanceof Element)) return;
    const line = event.target.closest<HTMLElement>('.cm-line, .cm-deletedLine');
    if (!line || !view.contentDOM.contains(line)) return;
    line.tabIndex = -1;
    event.stopPropagation();
  };
  const copy = (event: ClipboardEvent) => {
    if (!event.clipboardData) return;
    const selection = diffClipboardSelection(view);
    if (!selection) return;
    event.clipboardData.setData('text/plain', selection.preferred);
    event.preventDefault();
    event.stopPropagation();
  };
  const owner = view.dom.ownerDocument;
  view.dom.addEventListener('mousedown', press, true);
  owner.addEventListener('copy', copy, true);
  return { destroy() {
    view.dom.removeEventListener('mousedown', press, true);
    owner.removeEventListener('copy', copy, true);
  } };
});

function deletedBlock(node: Node) {
  const element = node.nodeType === Node.ELEMENT_NODE ? node as Element : node.parentElement;
  return element?.closest('.cm-deletedChunk');
}

/** A quote expands the selected lines into a Git hunk, including any touched deletion widgets. */
export function diffSelectionFragment(view: EditorView, range: Range, options?: { requireChange?: boolean }) {
  const { state } = view;
  const chunks = getChunks(state)?.chunks;
  if (!chunks) return null;
  const { doc } = state;
  const startWidget = deletedBlock(range.startContainer);
  const endWidget = deletedBlock(range.endContainer);
  const from = view.posAtDOM(range.startContainer, range.startOffset);
  const to = view.posAtDOM(range.endContainer, range.endOffset);
  const start = doc.lineAt(from);
  const end = doc.lineAt(to);
  const deletedLine = (widget: Element) => {
    const pos = view.posAtDOM(widget);
    const chunk = chunks.find(change => change.fromA < change.toA && Math.min(change.fromB, doc.length) === pos);
    return chunk && chunk.fromB > doc.length ? doc.lines + 1 : doc.lineAt(pos).number;
  };
  const firstDeletion = startWidget ? deletedLine(startWidget) : null;
  const lastDeletion = endWidget ? deletedLine(endWidget) : null;
  return formatDiffSelection(getOriginalDoc(state), doc, chunks, {
    fromLine: firstDeletion ?? (from === start.to ? start.number + 1 : start.number),
    toLine: lastDeletion !== null ? lastDeletion - 1 : (to === end.from ? end.number - 1 : end.number),
    deletedBlockLines: [firstDeletion, lastDeletion].filter((line): line is number => line !== null),
  }, options);
}
