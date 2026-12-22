import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import '@xterm/xterm/css/xterm.css';
import { getTerminalHistory, resizeTerminal, subscribeTerminalEvents, writeTerminalInput } from '@/api';
import type { TerminalEventVm } from '@/types';
import { attachTerminalClipboardKeys, type ClipboardAction } from '@/components/terminal/xterm-keyboard-clipboard';
import { attachTerminalDragScroll } from '@/components/terminal/xterm-drag-scroll';
import { TerminalContextMenu } from '@/components/terminal/TerminalContextMenu';
import { listen } from '@tauri-apps/api/event';
import { invokeCommand, isTauriRuntime } from '@/api/shared';
import { Button } from '@/components/ui/button';

const decode = (base64: string) => {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
};

const encode = (input: string) => {
  const bytes = new TextEncoder().encode(input);
  let binary = '';
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
};

/**
 * Renders a single terminal session via xterm.js. Keyboard input / paste is
 * base64-encoded on the way up; pty output chunks arrive base64-encoded over the
 * terminal event channel and are decoded here. Window resize drives a pty resize
 * after the fit addon recomputes the geometry.
 *
 * T14 cursor handoff: the backend history snapshot reports the ABSOLUTE stream
 * cursors (`base..end`) its bytes span, and every live output chunk carries the
 * same cursor (`endOffset`). Chunks fully covered by what was already written
 * are dropped; `trimmed` snapshots replay their retained suffix with an inline
 * note. The result: history replay and the live stream join with no gap and no
 * duplication, whatever order they resolve in.
 */
type ViewProps = { sessionId: string; active?: boolean; onSelectionQuote?: (text: string) => void };

// Browser previews have no native PTY manager. Mirror its first-owner semantics within this document.
const previewOwners = new Set<string>();
const previewReleases = new EventTarget();

export function TerminalView(props: ViewProps) {
  return <ControlledTerminal key={props.sessionId} {...props} />;
}

function ControlledTerminal(props: ViewProps) {
  const { sessionId } = props;
  const { t } = useTranslation();
  const [state, setState] = useState<'loading' | 'owned' | 'busy' | 'error'>('loading');
  const [attempt, retry] = useState(0);
  useEffect(() => {
    const desktop = isTauriRuntime();
    const token = crypto.randomUUID();
    let stopped = false;
    let held = false;
    let unlisten: (() => void) | undefined;
    const release = () => {
      if (!held) return;
      held = false;
      if (desktop) void invokeCommand('release_terminal_control', { sessionId, token }).catch(() => {});
      else { previewOwners.delete(sessionId); previewReleases.dispatchEvent(new Event(sessionId)); }
    };
    const claim = async () => {
      if (stopped || held) return;
      try {
        const granted = desktop ? await invokeCommand<boolean>('claim_terminal_control', { sessionId, token }) : !previewOwners.has(sessionId);
        if (granted) {
          held = true;
          if (!desktop) previewOwners.add(sessionId);
          if (stopped) release();
        }
        if (!stopped && (granted || !held)) setState(granted ? 'owned' : 'busy');
      } catch { if (!stopped && !held) setState('error'); }
    };
    // Listen before claiming so a release during the initial IPC cannot be lost.
    if (desktop) {
      void listen<string>('terminal-control-released', event => { if (event.payload === sessionId) void claim(); })
        .then(stop => { if (stopped) stop(); else { unlisten = stop; void claim(); } })
        .catch(() => { if (!stopped) setState('error'); });
    } else {
      previewReleases.addEventListener(sessionId, claim);
      unlisten = () => previewReleases.removeEventListener(sessionId, claim);
      void claim();
    }
    const dispose = () => {
      if (stopped) return;
      stopped = true;
      unlisten?.();
      release();
    };
    window.addEventListener('pagehide', dispose);
    return () => { window.removeEventListener('pagehide', dispose); dispose(); };
  }, [sessionId, attempt]);
  if (state === 'owned') return <TerminalSurface {...props} />;
  if (state === 'loading') return <span role="status">…</span>;
  return <div className="grid h-full place-items-center">
    <Button size="sm" variant="outline" onClick={() => {
      if (state === 'error') retry(value => value + 1);
      else void invokeCommand('focus_terminal_control', { sessionId }).catch(() => setState('error'));
    }}>{t(state === 'error' ? 'common.retry' : 'terminal.focusController')}</Button>
  </div>;
}

function TerminalSurface({
  sessionId,
  active = true,
  onSelectionQuote,
}: ViewProps) {
  const { t } = useTranslation();
  const hostRef = useRef<HTMLDivElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const [selectedText, setSelectedText] = useState<string | null>(null);
  // Mirror of the `active` prop for the mount-scoped observer closure below:
  // the panel hides inactive tabs by flipping a wrapper's `hidden` class, and
  // that collapse fires the host ResizeObserver. Fitting a hidden terminal
  // reads a 0×0 box and corrupts the geometry (see the observer comment), so
  // the observer consults this ref instead of the stale mount-time prop.
  const activeRef = useRef(active);
  useLayoutEffect(() => {
    activeRef.current = active;
    return () => { activeRef.current = false; };
  }, [active]);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;

    const term = new Terminal({
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace',
      fontSize: 13,
      lineHeight: 1.2,
      cursorBlink: true,
      allowTransparency: true,
      scrollback: 5000,
      theme: { background: 'transparent' },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    termRef.current = term;
    fitRef.current = fit;

    // T14: both sides speak the SAME absolute stream cursor. The snapshot
    // reports the window it replays (`base..end`); every live output chunk
    // carries the cursor through its last byte (`endOffset`). Joining is
    // therefore exact regardless of which arrives first: while the snapshot is
    // in flight, live chunks are buffered with their cursors; once it lands,
    // everything through the snapshot's `end` (snapshot or buffered live
    // bytes) is written once and later chunks are deduped against `writtenTo`.
    let joined = false; // snapshot request settled (success or failure)
    let writtenTo = 0; // absolute cursor through everything written so far
    let pendingLive: Array<{ base64: string; end: number }> = [];
    // C-12（评审 round 1）：快照在途期间的实时输出缓冲必须有上限。后端快照
    // 通常毫秒级返回，但 IPC 卡顿 / 后端繁忙时可拉长；长期运行的高产会话
    // （如 `yes`、日志 tail）会在窗口内无限堆积 base64 字符串。
    // F4-3（评审 round 4）：按**字节**计量而不是条数——单块最多 32 KiB
    // （后端 READ_BUF_SIZE），base64 膨胀 4/3 后每块约 42.7 KiB，512 条看似
    // 有限实则约 22 MiB/视图，而面板同时挂载全部会话（上限 8）→ 最坏约
    // 175 MiB。4 MiB 上限约等于 100 块，量级明确且与视图数无关地有界。
    const MAX_PENDING_LIVE_BYTES = 4 * 1024 * 1024;
    let pendingLiveBytes = 0;
    let pendingLiveDropped = false;
    // F4-2：last dropped chunk's end — the gap prompt is only correct when the
    // snapshot did NOT already cover the dropped range.
    let lastDroppedEnd = 0;

    // FIX 10: the pty byte stream is split at arbitrary byte boundaries, so a
    // multi-byte UTF-8 character (CJK, emoji) can straddle a chunk boundary.
    // A fresh TextDecoder per chunk would emit U+FFFD for the truncated
    // sequence and mangle the continuation bytes of the next chunk. One
    // stateful decoder in stream mode (`{ stream: true }`) carries the
    // incomplete sequence across writes and emits the character whole once
    // its tail arrives. Scoped per terminal instance; a new remount starts a
    // fresh decoder alongside a fresh history replay.
    const decoder = new TextDecoder();

    const writeBase64 = (base64: string) => {
      term.write(decoder.decode(decode(base64), { stream: true }));
    };

    const drainPendingLive = () => {
      // F4-2（评审 round 4）：只在实际存在快照未覆盖的缺口时提示。被丢弃的是
      // 最旧的块（end 最小），快照的 `end` 常常已经覆盖它们——此时丢弃无害，
      // 无条件打印缺口就是假阳性（把完整回放误报成缺内容）。
      if (pendingLiveDropped && writtenTo < lastDroppedEnd) {
        term.write('\x1b[90m[output gap while loading history]\x1b[0m\r\n');
      }
      pendingLiveDropped = false;
      // Flush buffered live chunks in arrival order, skipping the part the
      // snapshot already replayed.
      for (const pending of pendingLive) {
        if (pending.end <= writtenTo) continue;
        writeBase64(pending.base64);
        writtenTo = Math.max(writtenTo, pending.end);
      }
      pendingLive = [];
      pendingLiveBytes = 0;
    };

    // Guard against the async-subscription race: in dev React.StrictMode mounts
    // -> unmounts -> remounts, so `subscribeTerminalEvents` can resolve after the
    // first unmount. Without the flags below a stale listener leaks and later
    // writes pty output to the already-disposed terminal (xterm crashes on
    // `_renderer.value.dimensions`). Never deliver output to a dead terminal.
    let disposed = false;
    let unlisten: (() => void) | null = null;

    // FIX 09: subscribe BEFORE requesting the history snapshot. The two async
    // steps race: output produced between the snapshot being taken and the
    // listener being registered would be lost forever (the snapshot missed it
    // and nobody was listening). Registering first means every chunk arriving
    // during the snapshot round-trip is buffered in `pendingLive` with its
    // absolute cursor and joined by the snapshot's own cursor logic below —
    // no gap, no duplication, whichever order the promises settle in.
    void subscribeTerminalEvents((event: TerminalEventVm) => {
      if (disposed) return;
      if (event.sessionId !== sessionId) return;
      if (event.event === 'output') {
        const { base64, endOffset } = event;
        if (!joined) {
          // Snapshot still in flight: buffer with its absolute cursor, flush
          // after the join (same-cursor duplicates are dropped there).
          // C-12/F4-3: bounded by BYTES — drop the oldest chunk past the cap
          // and remember the dropped range's end (F4-2 decides whether it is
          // a real gap once the snapshot cursor is known).
          pendingLive.push({ base64, end: endOffset });
          pendingLiveBytes += base64.length;
          while (pendingLiveBytes > MAX_PENDING_LIVE_BYTES && pendingLive.length > 1) {
            const dropped = pendingLive.shift()!;
            pendingLiveBytes -= dropped.base64.length;
            pendingLiveDropped = true;
            lastDroppedEnd = dropped.end;
          }
          return;
        }
        // `writtenTo` is where this view has actually written up to; a chunk
        // ending at/below it was already rendered by the snapshot or an
        // earlier live chunk, so replaying it would duplicate output.
        if (endOffset <= writtenTo) return;
        writeBase64(base64);
        writtenTo = Math.max(writtenTo, endOffset);
      } else if (event.event === 'exited') {
        term.write('\r\n\x1b[90m[process exited]\x1b[0m\r\n');
      }
    }).then((fn) => {
      // If we already unmounted before the subscription resolved, drop it now
      // instead of leaving a live listener that writes to the disposed terminal.
      if (disposed) fn();
      else unlisten = fn;
    });

    // Restore this session's history from the backend (the single source of
    // truth shared by every window), so a terminal's scrollback survives any
    // remount — including detachment to a pop-out window and back.
    void getTerminalHistory(sessionId)
      .then((snapshot) => {
        if (disposed) return;
        joined = true;
        if (snapshot.trimmed) {
          // Front-trimmed: the retained window starts at `base`, not 0. Note
          // it in the scrollback instead of pretending nothing is missing.
          term.write('\x1b[90m[older output trimmed]\x1b[0m\r\n');
        }
        if (snapshot.base64) {
          writeBase64(snapshot.base64);
        }
        writtenTo = Math.max(writtenTo, snapshot.end);
        drainPendingLive();
      })
      .catch(() => {
        if (disposed) return;
        // No snapshot available: the live stream is the only source. Chunks
        // buffered so far carry absolute cursors starting from the session
        // origin, so replay them as-is.
        joined = true;
        drainPendingLive();
      });

    const dataDisposable = term.onData((data) => {
      if (disposed || !activeRef.current) return;
      // Surface an input write failure inline rather than silently dropping it
      // (fire-and-forget would hide a pty-write error behind a rejected promise).
      writeTerminalInput(sessionId, encode(data)).catch(() => {
        if (!disposed) term.write('\r\n\x1b[90m[input failed]\x1b[0m\r\n');
      });
    });

    // Drag-scroll-to-select: wheel during a drag extends the selection, and
    // holding the pointer past the top/bottom edge auto-scrolls (falls back
    // when xterm's native drag-scroll is not engaging). Attached against the
    // component host — stable DOM, independent of xterm's internal open timing.
    const dragScrollDisposable = attachTerminalDragScroll(term, host);
    const resizeDisposable = term.onResize(({ rows, cols }) => {
      if (!disposed && activeRef.current && rows > 0 && cols > 0) void resizeTerminal(sessionId, rows, cols).catch(() => {});
    });
    // 选区引用（连接→对话）：追踪选区有无，供父级浮层按钮引用到对话输入框。
    const selectionDisposable = onSelectionQuote
      ? term.onSelectionChange(() => {
          setSelectedText(term.hasSelection() ? term.getSelection() : null);
        })
      : null;

    // Refit and sync the pty size whenever the host box resizes.
    // TAB-SWITCH GEOMETRY GUARD: the panel keeps every session mounted and
    // hides inactive ones via a wrapper's `hidden` class. The browser fires
    // this observer when the box collapses to 0 on that flip; FitAddon then
    // reads 0×0 computed sizes and floors to the MINIMUM geometry (cols 2 /
    // rows 1) — the terminal buffer reflows at 2 columns AND the pty is
    // resized (SIGWINCH → the shell repaints), and switching back refits to
    // the real size but the reflow round-trip is lossy (wrapped lines
    // mis-align). The panel toggles `hidden` and `active` together, so
    // observer events on an inactive (hidden) tab are skipped wholesale; the
    // active-tab effect below refits when the tab becomes visible again.
    const observer = new ResizeObserver(() => {
      if (disposed) return;
      if (!activeRef.current) return;
      fit.fit();
    });
    observer.observe(host);

    const focusTerm = () => term.focus();
    host.addEventListener('focus', focusTerm);
    host.addEventListener('mousedown', focusTerm);

    return () => {
      disposed = true;
      observer.disconnect();
      dataDisposable.dispose();
      dragScrollDisposable();
      resizeDisposable.dispose();
      selectionDisposable?.dispose();
      host.removeEventListener('focus', focusTerm);
      host.removeEventListener('mousedown', focusTerm);
      unlisten?.();
      termRef.current = null;
      // Defer the terminal disposal past the current macrotask. xterm's Viewport
      // constructor queues `setTimeout(() => this.syncScrollArea())`, and that
      // method reads the unguarded `_renderer.value.dimensions`. Disposing here,
      // synchronously, races that timer (React.StrictMode unmounts a freshly-opened
      // terminal and hits it) and crashes with `_renderer.value.dimensions`.
      // Because the Viewport timer was scheduled during `open()` — before this
      // deferred callback — it fires first, while the terminal is still alive.
      const deferred = term;
      window.setTimeout(() => deferred.dispose(), 0);
    };
  }, [sessionId]);

  const clipboard = useRef<ReturnType<typeof attachTerminalClipboardKeys> | null>(null);
  const [clipboardError, setClipboardError] = useState<ClipboardAction | null>(null);
  useEffect(() => {
    setClipboardError(null);
    if (!active || !termRef.current) return;
    const binding = attachTerminalClipboardKeys(termRef.current, setClipboardError);
    clipboard.current = binding;
    return () => {
      clipboard.current = null;
      binding.dispose();
    };
  }, [active, sessionId]);

  // Refit + focus only while this terminal is the active tab. Every session stays
  // mounted (switching tabs toggles visibility, not remount), so a terminal that
  // was hidden while it kept buffering output must be refit (its host just went
  // from display:none to a real size) and focused again when shown. The panel
  // only marks a tab active when its wrapper is visible, so fitting here always
  // sees the real box; the mount-scoped observer above suppresses fit events
  // for inactive tabs (their collapsed 0×0 box would corrupt the geometry).
  useEffect(() => {
    if (!active) return;
    const term = termRef.current;
    const fit = fitRef.current;
    if (!term || !fit) return;
    const timer = window.setTimeout(() => {
      fit.fit();
      term.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  }, [active, sessionId]);

  return (
    <div className="relative h-full w-full px-3 py-2">
      <TerminalContextMenu
        termRef={termRef}
        onClipboard={action => void clipboard.current?.run(action)}
        selectedText={selectedText}
        onQuoteToConversation={onSelectionQuote}
      >
        {/* FIT MEASUREMENT CONTRACT: the host div (`data-terminal-host`) must
            carry NO padding. FitAddon proposes cols from the host's parent
            computed width minus the `.xterm` element's own padding only —
            host padding would be counted as usable columns and the last 2-3
            cells of every pty line would clip past the right edge. The
            visual inset therefore lives on this wrapper. */}
        <div
          data-terminal-host
          ref={hostRef}
          className="h-full w-full overflow-hidden bg-transparent"
        />
      </TerminalContextMenu>
      {clipboardError && (
        <div role="alert" className="pointer-events-none absolute right-3 top-2 rounded bg-background px-2 py-1 text-xs text-destructive">
          {clipboardError === 'paste' ? t('terminal.contextMenu.pasteDenied') : t('turnFiles.copySelectionFailed')}
        </div>
      )}
      {/* 选区引用（连接→对话）：选中文本后浮出，点击进入会话输入框。 */}
      {onSelectionQuote && selectedText ? (
        <button
          type="button"
          data-terminal-selection-quote="true"
          className="absolute right-3 top-2 z-10 rounded-md border border-border/60 bg-popover px-2 py-1 text-xs text-popover-foreground shadow-sm hover:bg-accent"
          onClick={() => {
            // `||` not `??`: getSelection() can legitimately be '' at click time
            // (the click itself may have collapsed the selection); `??` would
            // keep the empty string instead of falling back to the captured
            // selection, silently dropping the quote.
            const text = termRef.current?.getSelection() || selectedText;
            if (text) onSelectionQuote(text);
            termRef.current?.clearSelection();
            setSelectedText(null);
          }}
        >
          {t('terminal.quoteToConversation')}
        </button>
      ) : null}
    </div>
  );
}
