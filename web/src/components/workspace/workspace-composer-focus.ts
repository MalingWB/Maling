import { createContext, useCallback, useLayoutEffect, useRef, type RefObject } from 'react';

export function focusComposerEnd(target: HTMLTextAreaElement) {
  if (!target.isConnected || target.disabled || target.readOnly) return;
  target.focus();
  target.setSelectionRange(target.value.length, target.value.length);
}

export const WorkspaceComposerFocusContext = createContext(focusComposerEnd);

/** A compact Sheet must release its focus trap before the conversation editor can take focus. */
export function useWorkspaceComposerFocus(sheet: RefObject<HTMLDivElement | null>, dismiss: () => void, scope: string | null) {
  const pending = useRef<HTMLTextAreaElement | null>(null);
  useLayoutEffect(() => () => { pending.current = null; }, [scope]);
  const focus = useCallback((target: HTMLTextAreaElement) => {
    if (sheet.current?.dataset.state === 'open') {
      pending.current = target;
      dismiss();
    } else {
      focusComposerEnd(target);
    }
  }, [sheet, dismiss]);
  const cancel = useCallback(() => { pending.current = null; }, []);
  const afterClose = useCallback((event: Event) => {
    const target = pending.current;
    pending.current = null;
    if (!target?.isConnected || target.disabled || target.readOnly) return;
    event.preventDefault();
    focusComposerEnd(target);
  }, []);
  return { focus, cancel, afterClose };
}
