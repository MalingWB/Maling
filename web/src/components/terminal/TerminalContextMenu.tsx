import { useState } from 'react';
import type { ClipboardAction } from './xterm-keyboard-clipboard';
import { useTranslation } from 'react-i18next';
import { ClipboardPaste, Quote, Scan, Copy } from 'lucide-react';
import type { Terminal } from '@xterm/xterm';
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from '@/components/ui/context-menu';

/**
 * Right-click menu for the terminal surface.
 *
 * Root cause being fixed: xterm's right-click handling
 * (`Clipboard.rightClickHandler`) only prepares its hidden textarea for the
 * WEBVIEW's native context menu — it never shows a menu itself. This desktop
 * app suppresses native context menus (see Shell/Workspace shells), so right
 * click did nothing. This component renders an in-app menu instead:
 * copy / paste / select-all / quote-to-conversation.
 *
 * TREE IDENTITY CONTRACT (regression guard): the terminal host div must NEVER
 * be remounted after xterm has `open()`ed into it — a remount destroys the
 * xterm DOM (screen/viewport live inside it) and the terminal renders blank.
 * Therefore:
 * - The menu tree is stable from the FIRST render: the host div is the
 *   ContextMenuTrigger (asChild + Slot) from the start, so no later state
 *   flip can change the element type at that position.
 * - Radix merges its handlers onto the existing node without adding DOM.
 * - Menu actions read the terminal through the ref lazily at click time;
 *   before the terminal effect has run the items are simply disabled.
 *
 * Keyboard and menu share the active terminal binding. Never read on mount.
 */
export function TerminalContextMenu({
  termRef,
  onClipboard,
  children,
  onQuoteToConversation,
  selectedText,
}: {
  termRef: React.RefObject<Terminal | null>;
  onClipboard: (action: ClipboardAction) => void;
  children: React.ReactNode;
  /** Present only when selection quoting is wired (connection → conversation). */
  onQuoteToConversation?: (text: string) => void;
  /** Selection captured by TerminalView's onSelectionChange tracking — the
   * robust source for the quote item, immune to the selection being cleared
   * between menu open and item click. Only tracked when quoting is wired. */
  selectedText?: string | null;
}) {
  const { t } = useTranslation();
  // Refresh selection availability at menu open, including non-quoting sessions.
  const [mounted, setMounted] = useState(false);

  return (
    <ContextMenu onOpenChange={open => setMounted(open && !!termRef.current)}>
      {/* The host div itself is the trigger — asChild merges Radix's context
          menu handlers onto it without adding DOM or remounting it. */}
      <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
      <ContextMenuContent className="w-44">
        <ContextMenuItem
          data-terminal-menu-copy="true"
          disabled={!mounted || !termRef.current?.hasSelection()}
          onSelect={() => onClipboard('copy')}
        >
          <Copy className="size-3.5" />
          <span>{t('terminal.contextMenu.copy')}</span>
        </ContextMenuItem>
        <ContextMenuItem
          data-terminal-menu-paste="true"
          disabled={!mounted}
          onSelect={() => onClipboard('paste')}
        >
          <ClipboardPaste className="size-3.5" />
          <span>{t('terminal.contextMenu.paste')}</span>
        </ContextMenuItem>
        <ContextMenuItem
          data-terminal-menu-select-all="true"
          disabled={!mounted}
          onSelect={() => termRef.current?.selectAll()}
        >
          <Scan className="size-3.5" />
          <span>{t('terminal.contextMenu.selectAll')}</span>
        </ContextMenuItem>
        {onQuoteToConversation ? (
          <ContextMenuItem
            data-terminal-menu-quote="true"
            // Quoting is wired ⇔ TerminalView tracks selectedText, so the
            // captured state is authoritative here. The live hasSelection()
            // check would silently disable the item when the selection got
            // cleared by the menu interaction itself.
            disabled={!mounted || !selectedText}
            onSelect={() => {
              // `||` not `??`: an empty live selection must fall back to the
              // captured text, not win over it.
              const text = termRef.current?.getSelection() || selectedText;
              if (text) onQuoteToConversation(text);
            }}
          >
            <Quote className="size-3.5" />
            <span>{t('terminal.quoteToConversation')}</span>
          </ContextMenuItem>
        ) : null}
      </ContextMenuContent>
    </ContextMenu>
  );
}
