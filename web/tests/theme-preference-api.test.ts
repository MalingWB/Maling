import { afterEach, describe, expect, it } from 'vitest';
import { browserApi } from '../src/api/browser';
import { browserPreviewState } from '../src/api/browserState';
import type { AppearancePreference, PersonalizationPreference } from '../src/types';

describe('theme preference API contract', () => {
  const original = browserPreviewState.getPreferences();

  afterEach(() => {
    browserPreviewState.setPreferences(original);
  });

  it('returns the canonical complete preference after saving theme, scheme, and quality together', async () => {
    browserPreviewState.setPreferences({
      ...original,
      appearance: { ...original.appearance, themeId: 'builtin.gold-band' },
    });
    const appearance: AppearancePreference = {
      schemaVersion: 2,
      themeId: 'builtin.tech-neutral',
      colorScheme: 'dark',
      visualQualityByTheme: {},
    };

    const personalization: PersonalizationPreference = {
      ...original.personalization,
      wallpaper: {
        byColorScheme: {
          light: { ...original.personalization.wallpaper.byColorScheme.light, image: { source: 'theme' } },
          dark: { ...original.personalization.wallpaper.byColorScheme.dark, image: { source: 'theme' } },
        },
      },
      typography: {
        ...original.personalization.typography,
        ui: {
          fontStack: { source: 'custom', families: ['Segoe UI', 'Microsoft YaHei UI'] },
          fontSize: { source: 'custom', px: 16 },
        },
      },
    };
    const canonicalPersonalization: PersonalizationPreference = {
      ...personalization,
      wallpaper: {
        byColorScheme: {
          light: { ...personalization.wallpaper.byColorScheme.light, image: { source: 'none' } },
          dark: { ...personalization.wallpaper.byColorScheme.dark, image: { source: 'none' } },
        },
      },
    };

    const saved = await browserApi.saveDesktopPreferences(
      appearance,
      personalization,
      original.language,
      original.useLocalClaude,
      original.verboseLogging,
      original.browser,
    );

    expect(saved.appearance).toEqual(appearance);
    expect(browserPreviewState.getPreferences().appearance).toEqual(appearance);
    expect(saved.appearance).not.toBe(appearance);
    expect(saved.appearance.visualQualityByTheme).not.toBe(appearance.visualQualityByTheme);
    expect(saved.personalization).toEqual(canonicalPersonalization);
    expect(browserPreviewState.getPreferences().personalization).toEqual(canonicalPersonalization);
    expect(personalization.wallpaper.byColorScheme.light.image.source).toBe('theme');
    expect(personalization.wallpaper.byColorScheme.dark.image.source).toBe('theme');
    expect(saved.personalization).not.toBe(personalization);
    expect(saved.personalization.typography.ui).not.toBe(personalization.typography.ui);
  });

  it('roundtrips the default theme without manufacturing quality preferences', async () => {
    const saved = await browserApi.saveDesktopPreferences(
      {
        schemaVersion: 2,
        themeId: 'builtin.gold-band',
        colorScheme: 'system',
        visualQualityByTheme: {},
      },
      original.personalization,
      original.language,
      original.useLocalClaude,
      original.verboseLogging,
      original.browser,
    );

    expect(saved.appearance.themeId).toBe('builtin.gold-band');
    expect(saved.appearance.visualQualityByTheme).toEqual({});
  });
});
