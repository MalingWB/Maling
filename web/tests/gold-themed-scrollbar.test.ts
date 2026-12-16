import { readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { ACP_RAW_SCROLL_AREA_CLASS_NAME, ACP_SESSION_SCROLL_AREA_CLASS_NAME } from '../src/components/acp/ACPChatDialog';
import {
  GOLD_CONVERSATION_SCROLLBAR_CLASS,
  GOLD_THEMED_SCROLLBAR_CLASS,
  goldThemedScrollbarClassName,
} from '../src/lib/themed-scrollbar';
import { builtinThemes } from '../src/themes/builtin-themes';

function parseRgba(value: string) {
  const match = /^rgba\((\d+),(\d+),(\d+),(\d*\.?\d+)\)$/u.exec(value);
  expect(match, `${value} should be an explicit bounded rgba color`).not.toBeNull();
  return {
    rgb: match!.slice(1, 4).map(Number),
    alpha: Number(match![4]),
  };
}

describe('Gold themed scrollbar', () => {
  it('keeps the themed scrollbar class attached to ACP scroll containers', () => {
    expect(ACP_SESSION_SCROLL_AREA_CLASS_NAME).toContain(GOLD_THEMED_SCROLLBAR_CLASS);
    expect(ACP_SESSION_SCROLL_AREA_CLASS_NAME).toContain('overflow-y-auto');
    expect(ACP_RAW_SCROLL_AREA_CLASS_NAME).toContain(GOLD_THEMED_SCROLLBAR_CLASS);
    expect(ACP_RAW_SCROLL_AREA_CLASS_NAME).toContain('overflow-y-auto');
  });

  it('keeps the utility composable with caller classes', () => {
    expect(goldThemedScrollbarClassName('h-full', false, 'overflow-auto')).toBe(
      `${GOLD_THEMED_SCROLLBAR_CLASS} h-full overflow-auto`,
    );
  });

  it('defines token-based scrollbar colors instead of relying only on color-scheme', () => {
    const styles = readFileSync(path.resolve(__dirname, '../src/styles.css'), 'utf8');

    expect(styles).toContain(`.${GOLD_THEMED_SCROLLBAR_CLASS}`);
    expect(styles).toContain('*::-webkit-scrollbar-thumb');
    expect(styles).toContain('*::-webkit-scrollbar-button');
    expect(styles).toContain('--gold-scrollbar-track');
    expect(styles).toContain('--gold-scrollbar-thumb');
    expect(styles).toContain('--gold-scrollbar-thumb-hover');
    expect(styles).toContain(`.${GOLD_THEMED_SCROLLBAR_CLASS}::-webkit-scrollbar-thumb`);
    expect(styles).toContain(`.${GOLD_THEMED_SCROLLBAR_CLASS}::-webkit-scrollbar-button`);
    expect(styles).toContain('@supports not (scrollbar-width: thin)');
    // Only the conversation opts into transparent WebKit painting on hybrid engines.
    expect(styles.match(/[^{}]+\{[^{}]*scrollbar-(?:width|color): auto;[^{}]*\}/gu)?.map(rule => rule.trim().split(' {')[0])).toEqual(['.gold-themed-scrollbar.gold-conversation-scrollbar']);
    expect(styles).toContain('.gold-themed-scrollbar.gold-conversation-scrollbar::-webkit-scrollbar-track-piece');
  });

  it('keeps each theme scrollbar low contrast with neutral or foreground colors', () => {
    for (const theme of builtinThemes) {
      for (const schemeName of ['light', 'dark'] as const) {
        const semantic = theme.schemes[schemeName].semantic;
        const track = parseRgba(semantic.scrollbarTrack);
        const thumb = parseRgba(semantic.scrollbarThumb);
        const hover = parseRgba(semantic.scrollbarThumbHover);

        for (const [name, color] of Object.entries({ track, thumb, hover })) {
          const hex = `#${color.rgb.map((channel) => channel.toString(16).padStart(2, '0')).join('')}`;
          const neutral = new Set(color.rgb).size === 1;
          expect(neutral || hex === semantic.foreground.toLowerCase(), `${theme.id}/${schemeName} ${name} color`).toBe(true);
        }
        expect(thumb.rgb).toEqual(hover.rgb);
        expect(track.alpha).toBeLessThan(thumb.alpha);
        expect(thumb.alpha).toBeLessThan(hover.alpha);
        expect(hover.alpha).toBeLessThanOrEqual(0.4);
      }
    }
  });

  it('uses Gold Band tokens for shadcn ScrollArea scrollbars', () => {
    const scrollArea = readFileSync(path.resolve(__dirname, '../src/components/ui/scroll-area.tsx'), 'utf8');

    expect(scrollArea).toContain('p-[var(--gb-scrollbar-thumb-inset)]');
    expect(scrollArea).toContain('w-[var(--gb-scrollbar-width)]');
    expect(scrollArea).toContain('h-[var(--gb-scrollbar-width)]');
    expect(scrollArea).toContain('min-h-[var(--gb-scrollbar-min-length)]');
    expect(scrollArea).toContain('rounded-[var(--gb-scrollbar-thumb-radius)]');
    expect(scrollArea).toContain('bg-[var(--gold-scrollbar-track)]');
    expect(scrollArea).toContain('bg-[var(--gold-scrollbar-thumb)]');
    expect(scrollArea).toContain('bg-[var(--gold-scrollbar-thumb-hover)]');
    expect(scrollArea).not.toContain('bg-border');
  });

  it('keeps the conversation viewport scrollbar quieter than the global scrollbar', () => {
    const viewport = readFileSync(path.resolve(__dirname, '../src/components/conversation/ConversationViewport.tsx'), 'utf8');
    const styles = readFileSync(path.resolve(__dirname, '../src/styles.css'), 'utf8');
    const fallback = readFileSync(path.resolve(__dirname, '../src/webview-compatibility.css'), 'utf8');

    expect(viewport).toContain('cn(GOLD_CONVERSATION_SCROLLBAR_CLASS, scrollClassName)');
    expect(GOLD_CONVERSATION_SCROLLBAR_CLASS).toBe('gold-conversation-scrollbar');
    expect(styles).not.toContain('--gold-conversation-scrollbar-track');
    expect(styles).toContain('--gold-conversation-scrollbar-thumb: color-mix(in srgb, var(--foreground) 8%, transparent)');
    expect(styles).toContain('--gold-conversation-scrollbar-thumb-hover: color-mix(in srgb, var(--foreground) 15%, transparent)');
    expect(styles).toMatch(/\.gold-themed-scrollbar\.gold-conversation-scrollbar:hover::-webkit-scrollbar-track \{\s*background: transparent;/u);
    expect(styles).toContain('.gold-themed-scrollbar.gold-conversation-scrollbar::-webkit-scrollbar-thumb');
    expect(styles).toMatch(/\.gold-themed-scrollbar\.gold-conversation-scrollbar \{\s*scrollbar-color: var\(--gold-conversation-scrollbar-thumb\) transparent;/u);
    // The conversation scrollbar renders thinner than the global 10px webkit fallback.
    expect(styles).toMatch(/\.gold-themed-scrollbar\.gold-conversation-scrollbar::-webkit-scrollbar \{\s*width: 8px;\s*height: 8px;/u);
    // The fallback WebView lacks color-mix(), so its thumb tokens stay explicit rgba().
    expect(fallback).toContain('--gold-conversation-scrollbar-thumb: rgba(0, 0, 0, 0.14)');
    expect(fallback).toContain('--gold-conversation-scrollbar-thumb-hover: rgba(0, 0, 0, 0.22)');
    expect(fallback).not.toMatch(/--gold-conversation-scrollbar-thumb:\s*color-mix/u);
  });

  it('limits the conversation scrollbar to messages while the composer uses a stable viewport layer', () => {
    const dialog = readFileSync(path.resolve(__dirname, '../src/components/acp/ACPChatDialog.tsx'), 'utf8');
    const viewport = readFileSync(path.resolve(__dirname, '../src/components/conversation/ConversationViewport.tsx'), 'utf8');

    expect(dialog).toContain('<ConversationViewportFooter');
    expect(dialog).toContain('data-acp-conversation-footer="viewport"');
    expect(dialog).not.toContain('"sticky bottom-0 z-20 mt-auto shrink-0",');
    expect(dialog).toContain('wallpaperSurface ? "bg-transparent" : "bg-background"');
    expect(dialog).toContain('className="absolute right-4 top-0 z-30 -translate-y-[calc(100%+1rem)]');
    expect(viewport).toContain('data-conversation-viewport-footer="true"');
    expect(viewport).toContain('style={hasFooter ? { paddingBottom:');
    expect(viewport).toContain("new ResizeObserver");
  });

  it('keeps the right workspace dock on the themed native scrollbar path', () => {
    const styles = readFileSync(path.resolve(__dirname, '../src/styles.css'), 'utf8');
    const rail = readFileSync(path.resolve(__dirname, '../src/components/workspace/RightWorkspaceDock.tsx'), 'utf8');

    expect(rail).toContain('[scrollbar-width:none]');
    expect(styles).not.toContain('right-workspace-tab-scrollbar');
  });
});
