/**
 * Keyboard shortcut predicates for the workspace shell. Pure so the ownership rules can be
 * pinned by unit tests without mounting the shell.
 */

export function isCloseTabShortcut(event: Pick<KeyboardEvent, 'key' | 'metaKey' | 'ctrlKey' | 'shiftKey' | 'altKey'>): boolean {
  if (!(event.metaKey || event.ctrlKey) || event.shiftKey || event.altKey) return false;
  return event.key.toLowerCase() === 'w';
}

/**
 * Whether the focused element owns Cmd/Ctrl+W itself: text fields (composer), the terminal and
 * the in-app browser. The CodeMirror file editor is a contenteditable inside `.cm-editor` but does
 * not own the keystroke, so the shortcut closes the tab while editing like in an IDE.
 */
export function targetOwnsCloseTabShortcut(target: Element | null): boolean {
  if (!target || typeof target.closest !== 'function') return false;
  const element = target as HTMLElement;
  if (target.closest('.xterm, [data-browser-viewport]')) return true;
  const isTextField = (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA')
    && !target.closest('.cm-editor');
  const isOtherEditable = isEditable(element) && !target.closest('.cm-editor');
  return isTextField || isOtherEditable;
}

/** jsdom does not compute `isContentEditable`; fall back to the attribute so tests and the app agree. */
function isEditable(element: HTMLElement): boolean {
  if (element.isContentEditable) return true;
  const attribute = element.getAttribute('contenteditable');
  return attribute !== null && attribute.toLowerCase() !== 'false';
}
