import type { Terminal } from '@xterm/xterm';
import { invokeCommand, isTauriRuntime } from '@/api/shared';

export type ClipboardAction = 'copy' | 'paste';

/** One binding per active terminal. A pending read cannot cross a tab switch. */
export function attachTerminalClipboardKeys(
  term: Terminal,
  report: (failure: ClipboardAction | null) => void,
) {
  let disposed = false;
  const run = async (action: ClipboardAction) => {
    if (disposed) return;
    report(null);
    try {
      if (action === 'copy') {
        const text = term.getSelection();
        if (!text) return;
        if (isTauriRuntime()) await invokeCommand<void>('write_terminal_clipboard', { text });
        else await navigator.clipboard.writeText(text);
      } else {
        const text = isTauriRuntime()
          ? await invokeCommand<string>('read_terminal_clipboard')
          : await navigator.clipboard.readText();
        if (!disposed && text) term.paste(text);
      }
    } catch {
      if (!disposed) report(action);
    }
  };

  term.attachCustomKeyEventHandler(event => {
    // Cmd+C/V stay native. Preserve AltGr, IME input and Ctrl+C without a selection.
    if (event.type !== 'keydown' || !event.ctrlKey || event.metaKey || event.altKey || event.isComposing) return true;
    const key = event.key.toLowerCase();
    if (key !== 'v' && !(key === 'c' && (event.shiftKey || term.hasSelection()))) return true;
    // Returning false stops xterm's key conversion, not the WebView's DOM paste.
    // A non-cancelable event must remain on the native path alone.
    if (!event.defaultPrevented && event.cancelable) {
      event.preventDefault();
      event.stopPropagation();
      void run(key === 'v' ? 'paste' : 'copy');
    }
    return false;
  });
  return {
    run,
    dispose() {
      disposed = true;
      term.attachCustomKeyEventHandler(() => true);
    },
  };
}
