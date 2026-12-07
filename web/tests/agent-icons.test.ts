import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { AGENT_ICON_ACCEPT, DEFAULT_AGENT_ICON_KEY, MAX_AGENT_ICON_BYTES, agentIconClass, agentIconSrc, readAgentIconFile } from '../src/lib/agent-icons';

afterEach(() => vi.unstubAllGlobals());

const monochromeFilter = /brightness-0|invert|grayscale/;
const readBundledIcon = (iconKey: string) => readFileSync(new URL(`../public/agent-icons/${iconKey}.svg`, import.meta.url), 'utf8');

describe('agent icon helpers', () => {
  it('preserves official icon bounds in compact session lists', () => {
    expect(agentIconClass('codex', 'size-3')).toContain('scale-125');
    for (const iconKey of ['claude', 'gemini', 'opencode']) {
      expect(agentIconClass(iconKey, 'size-3')).not.toContain('scale-');
    }
    expect(agentIconClass('codex', 'size-4', { compensateWhitespace: false })).not.toContain('scale-125');
  });

  it('applies whitespace compensation on padded seats that opt in', () => {
    expect(agentIconClass('codex', 'size-4', { compensateWhitespace: true })).toContain('scale-125');
    expect(agentIconClass('claude', 'size-4', { compensateWhitespace: true })).not.toContain('scale-');
  });

  it('ships one local SVG per catalog key and renders it without color filters', () => {
    const catalog = JSON.parse(readFileSync(new URL('../../resources/agent-catalog.json', import.meta.url), 'utf8'));
    for (const { iconKey } of catalog.agents) {
      expect(agentIconSrc(iconKey)).toBe(`/agent-icons/${iconKey}.svg`);
      expect(readBundledIcon(iconKey), iconKey).toMatch(/<svg\b[\s\S]+<\/svg>\s*$/);
      expect(agentIconClass(iconKey, 'size-4'), iconKey).not.toMatch(monochromeFilter);
    }
  });

  it('uses the gradients from the Gemini CLI brand icon', () => {
    const icon = readBundledIcon('gemini');
    expect(icon).toContain('stop-color="#406AFB"');
    expect(icon).toContain('stop-color="#D698FC"');
  });

  it.each([
    ['cursor', '#26251E', '#EDECEC'],
    ['opencode', '#1F1F1F', '#EEEEEE'],
    ['pi-acp', '#111111', '#F6F6F6'],
  ])('bundles the official light and dark variants of %s', (iconKey, light, dark) => {
    const icon = readBundledIcon(iconKey);
    expect(icon.toUpperCase()).toContain(light);
    expect(icon.toUpperCase()).toContain(dark);
    expect(icon).toMatch(/@media\s*\(\s*prefers-color-scheme:\s*dark\s*\)/);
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
