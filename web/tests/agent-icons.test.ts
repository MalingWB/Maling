import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { AGENT_ICON_ACCEPT, DEFAULT_AGENT_ICON_KEY, MAX_AGENT_ICON_BYTES, agentIconClass, agentIconSrc, readAgentIconFile } from '../src/lib/agent-icons';

afterEach(() => vi.unstubAllGlobals());

const monochromeFilter = /brightness-0|invert|grayscale/;

describe('agent icon helpers', () => {
  it('keeps visual-weight scale on session list icons by default', () => {
    expect(agentIconClass('codex', 'size-3')).toContain('scale-125');
    expect(agentIconClass('gemini', 'size-3')).toContain('scale-110');
    expect(agentIconClass('opencode', 'size-3')).toContain('scale-110');
    expect(agentIconClass('claude', 'size-3')).not.toContain('scale-');
    expect(agentIconClass('codex', 'size-4', { compensateWhitespace: false })).not.toContain('scale-125');
  });

  it('applies whitespace compensation on padded seats that opt in', () => {
    expect(agentIconClass('codex', 'size-4', { compensateWhitespace: true })).toContain('scale-125');
    expect(agentIconClass('gemini', 'size-4', { compensateWhitespace: true })).toContain('scale-110');
    expect(agentIconClass('opencode', 'size-4', { compensateWhitespace: true })).toContain('scale-110');
    expect(agentIconClass('claude', 'size-4', { compensateWhitespace: true })).not.toContain('scale-');
  });

  it('ships one colored SVG per catalog key and preserves its colors across themes', () => {
    const catalog = JSON.parse(readFileSync(new URL('../../resources/agent-catalog.json', import.meta.url), 'utf8'));
    for (const { iconKey } of catalog.agents) {
      const svg = readFileSync(new URL(`../public/agent-icons/${iconKey}.svg`, import.meta.url), 'utf8');
      const paints = [...svg.matchAll(/(?:fill|stroke|stop-color)="\#([a-f0-9]{6})"/gi)];
      expect(paints.some(([, color]) => new Set(color.match(/../g)).size > 1), iconKey).toBe(true);
      expect(agentIconClass(iconKey, 'size-4'), iconKey).not.toMatch(monochromeFilter);
    }
  });

  it.each([DEFAULT_AGENT_ICON_KEY, 'agent', 'https://example.com/icon.svg', 'data:image/png;base64,aWNvbg=='])('preserves the original colors of %s', (iconKey) => {
    expect(agentIconClass(iconKey, 'size-4')).not.toMatch(monochromeFilter);
  });

  it('routes the Gold Band icon to the app logo', () => {
    expect(DEFAULT_AGENT_ICON_KEY).toBe('gold-band');
    expect(agentIconSrc(DEFAULT_AGENT_ICON_KEY)).toBe('/logo.svg');
    expect(agentIconSrc('')).toBe('/logo.svg');
    expect(agentIconSrc('claude')).toBe('/agent-icons/claude.svg');
  });

  it('imports supported local images as stable data URIs', async () => {
    class StubFileReader {
      result: string | ArrayBuffer | null = null;
      onload: null | (() => void) = null;
      onerror: null | (() => void) = null;

      readAsDataURL() {
        this.result = 'data:image/png;base64,aWNvbg==';
        this.onload?.();
      }
    }
    vi.stubGlobal('FileReader', StubFileReader);

    const result = await readAgentIconFile({ type: 'image/png', size: 4 } as File);

    expect(result).toBe('data:image/png;base64,aWNvbg==');
    expect(AGENT_ICON_ACCEPT).toContain('image/svg+xml');
  });

  it('rejects unsupported or oversized local icons', async () => {
    await expect(readAgentIconFile({ type: 'image/gif', size: 4 } as File))
      .rejects.toThrow('agent-icon.unsupported-image-type');
    await expect(readAgentIconFile({ type: 'image/png', size: MAX_AGENT_ICON_BYTES + 1 } as File))
      .rejects.toThrow('agent-icon.image-too-large');
  });
});
