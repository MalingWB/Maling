import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import i18n, { displayAppError, loadI18nLanguage } from '@/i18n';
import en from '@/locales/en.json';
import es from '@/locales/es.json';
import jaJP from '@/locales/ja-JP.json';
import koKR from '@/locales/ko-KR.json';
import ptBR from '@/locales/pt-BR.json';
import zhCN from '@/locales/zh-CN.json';
import zhTW from '@/locales/zh-TW.json';

const localeCatalogs = {
  'zh-CN': zhCN,
  'zh-TW': zhTW,
  en,
  'ja-JP': jaJP,
  'ko-KR': koKR,
  'pt-BR': ptBR,
  es,
};

const catalogLocales = Object.keys(localeCatalogs) as Array<keyof typeof localeCatalogs>;

async function restoreTestCatalogs() {
  for (const [locale, catalog] of Object.entries(localeCatalogs)) {
    i18n.addResourceBundle(locale, 'translation', catalog, true, true);
  }
  i18n.removeResourceBundle('en', 'fallback-test');
  i18n.removeResourceBundle('es', 'fallback-test');
  await i18n.changeLanguage('zh-CN');
}

function leafKeys(value: unknown, prefix = ''): string[] {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return [prefix];
  return Object.entries(value).flatMap(([key, child]) =>
    leafKeys(child, prefix ? `${prefix}.${key}` : key));
}

describe('UI locale loading contract', () => {
  afterEach(restoreTestCatalogs);

  it('renders the model discovery failure with the matching ACP translation in all seven locales', async () => {
    for (const locale of catalogLocales) {
      await loadI18nLanguage(locale);
      const message = displayAppError(i18n.getFixedT(locale), { code: 'acp.model-config-unavailable', params: {} });
      expect(message, locale).toBe(localeCatalogs[locale].errors.acp['model-config-unavailable']);
    }
  });

  it('explains ACP ownership, evidence, publication and continuation errors in every locale', async () => {
    for (const locale of catalogLocales) {
      await loadI18nLanguage(locale);
      const t = i18n.getFixedT(locale);
      const reasons = [
        'attempt-busy', 'attempt-owner-unverified', 'control-unavailable', 'log-invalid-scope',
        'log-invalid-evidence', 'log-unsupported-damage', 'log-index-conflict', 'log-recheck-required',
        'log-maintenance-pending', 'log-history-only', 'log-backup-failed', 'log-insufficient-space',
        'log-publish-failed', 'log-io-failed', 'log-cancelled',
      ];
      const messages = reasons.map(reason => {
        const code = 'acp.' + reason;
        const label = displayAppError(t, { code, params: {} });
        expect(label, locale + ' ' + code).not.toBe(t('errors.app.unexpected', { message: '' }));
        expect(label).not.toMatch(/\{\{|^errors\./);
        return label;
      });
      expect(new Set(messages).size, locale).toBe(reasons.length);
      const summary = t('acp.logMaintenance.summary', { records: 510, offset: 2300802, bytes: 48501 });
      for (const expected of ['510', '2300802', '48501']) expect(summary, locale).toContain(expected);
      expect(t('acp.logMaintenance.lastTrusted', { time: '08:35' }), locale).toContain('08:35');
      expect(t('acp.logMaintenance.title.timeline')).not.toBe(t('acp.logMaintenance.title.raw'));
      expect(t('acp.logMaintenance.inspect.timeline')).not.toBe(t('acp.logMaintenance.inspect.raw'));
    }
  });

  it('localizes Multica claim and start errors, including the invalid response field', async () => {
    const field = 'task.flow.inputs';
    for (const locale of catalogLocales) {
      await loadI18nLanguage(locale);
      const t = i18n.getFixedT(locale);
      for (const reason of ['claim-forbidden', 'not-claimable', 'claim-unconfirmed', 'claim-invalid-response',
        'claim-invalid-field', 'task-changed', 'runtime-busy', 'registration-failed', 'start-unconfirmed', 'token-invalid']) {
        const params = reason === 'claim-invalid-field' ? { field } : {};
        const message = displayAppError(t, { code: `multica.${reason}`, params });
        expect(message, `${locale} ${reason}`).not.toBe(t('errors.app.unexpected', { message: '' }));
        if (reason === 'claim-invalid-field') expect(message, locale).toContain(field);
      }
    }
  });

  it('distinguishes a busy local history from unavailable remote settings in every locale', async () => {
    for (const [locale, catalog] of Object.entries(localeCatalogs)) {
      await loadI18nLanguage(locale);
      const t = i18n.getFixedT(locale);
      const busy = displayAppError(t, { code: 'remote.history-busy', params: {} });
      const disconnected = displayAppError(t, { code: 'remote.source-not-configured', params: {} });
      expect(busy, locale).toBe(catalog.errors.remote['history-busy']);
      expect(disconnected, locale).toBe(catalog.errors.remote['source-not-configured']);
      expect(busy, locale).not.toBe(disconnected);
    }
  });

  it('keeps composer hints focused on the @ and / shortcuts in every locale', () => {
    for (const [locale, { acp }] of Object.entries(localeCatalogs)) {
      for (const hint of [acp.shortcuts, acp.shortcutsWithRole]) {
        expect(hint, locale).toContain('@');
        expect(hint, locale).toContain('/');
        expect(hint, locale).not.toMatch(/[+＋]/);
      }
    }
  });

  it('keeps every locale key set identical to English', () => {
    const baseline = leafKeys(en).sort();
    for (const [locale, catalog] of Object.entries(localeCatalogs)) {
      expect(leafKeys(catalog).sort(), locale).toEqual(baseline);
    }
  });

  it('keeps locale catalogs behind dynamic imports', () => {
    const source = readFileSync(
      fileURLToPath(new URL('../src/i18n.ts', import.meta.url)),
      'utf8',
    );

    expect(source).not.toMatch(/import\s+\w+\s+from\s+['"]\.\/locales\//);
    for (const locale of catalogLocales) {
      expect(source).toContain(`import(\"./locales/${locale}.json\")`);
    }
  });

  it('loads the canonical language before publishing bootstrap and saved preferences', () => {
    const source = readFileSync(
      fileURLToPath(new URL('../src/App.tsx', import.meta.url)),
      'utf8',
    );
    const bootstrapLoad = source.indexOf(
      'const tag = await loadI18nLanguage(bootstrap.preferences.language);',
    );
    const bootstrapPublish = source.indexOf('applyBootstrap(bootstrap);', bootstrapLoad);
    const savedLoad = source.indexOf(
      'const tag = await loadI18nLanguage(saved.language);',
      bootstrapPublish,
    );
    const savedPublish = source.indexOf(
      'setBootstrap((current) => current ? { ...current, preferences: saved } : current);',
      savedLoad,
    );

    expect(bootstrapLoad).toBeGreaterThan(-1);
    expect(bootstrapPublish).toBeGreaterThan(bootstrapLoad);
    expect(savedLoad).toBeGreaterThan(bootstrapPublish);
    expect(savedPublish).toBeGreaterThan(savedLoad);
  });

  it('registers only the requested locale when the resource store is empty', async () => {
    for (const locale of catalogLocales) {
      i18n.removeResourceBundle(locale, 'translation');
    }

    await loadI18nLanguage('ja-jp');

    expect(i18n.language).toBe('ja-JP');
    for (const locale of catalogLocales) {
      expect(i18n.hasResourceBundle(locale, 'translation'), locale).toBe(locale === 'ja-JP');
    }
  });

  it('does not resolve an ordinary missing key from English', async () => {
    i18n.addResourceBundle('en', 'fallback-test', { onlyInEnglish: 'English fallback' });
    i18n.addResourceBundle('es', 'fallback-test', {});
    await i18n.changeLanguage('es');

    expect(i18n.options.fallbackLng).toBe(false);
    expect(i18n.t('onlyInEnglish', { ns: 'fallback-test' })).toBe('onlyInEnglish');
  });
});

const reservedTerms = [
  { name: 'CI/CD', matches: (text: string) => text.includes('CI/CD') },
  { name: 'GitHub', matches: (text: string) => text.includes('GitHub') },
  { name: 'Agent', matches: (text: string) => /\bAgents?\b/i.test(text) },
  { name: 'worktree', matches: (text: string) => /\bworktrees?\b/i.test(text) },
  { name: 'Workflow', matches: (text: string) => /\bWorkflows?\b/i.test(text) },
  { name: 'MCP', matches: (text: string) => /\bMCP\b/.test(text) },
  { name: 'ACP', matches: (text: string) => /\bACP\b/.test(text) },
  { name: 'Git', matches: (text: string) => /\bGit\b/i.test(text) },
];

function leafText(value: unknown, prefix = ''): Array<[string, string]> {
  if (typeof value === 'string') return [[prefix, value]];
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new Error(`locale leaf ${prefix || '<root>'} is not a string`);
  }
  return Object.entries(value).flatMap(([key, child]) =>
    leafText(child, prefix ? `${prefix}.${key}` : key));
}

function placeholdersOf(text: string): string[] {
  return (text.match(/\{\{[^}]+\}\}/g) ?? []).sort();
}

describe('UI locale catalog contract', () => {
  const source = new Map(leafText(zhCN));
  const localized = Object.entries(localeCatalogs)
    .filter(([locale]) => locale !== 'zh-CN')
    .map(([locale, catalog]) => [locale, new Map(leafText(catalog))] as const);

  it.each([
    ['zh-CN', '插件', '插件', '命令'],
    ['zh-TW', '外掛', '外掛', '指令'],
    ['en', 'Plugins', 'plugin', 'Command'],
    ['ja-JP', 'プラグイン', 'プラグイン', 'コマンド'],
    ['ko-KR', '플러그인', '플러그인', '명령어'],
    ['pt-BR', 'Plugins', 'plugin', 'Comando'],
    ['es', 'Complementos', 'complemento', 'Comando'],
  ] as const)('uses consistent plugin terminology in %s', (locale, tab, noun, command) => {
    const { contextManagement, errors, forge, plugin } = localeCatalogs[locale];
    const page = contextManagement.skills.plugins;
    expect(page.tab).toBe(tab);
    for (const text of [
      page.loading, page.empty, errors.plugin['package-limit'], forge.itemsPrefill.kind.pluginPackage,
      plugin.skillConfirm, plugin.roleConfirm, plugin.directoryHint, plugin.openDetails,
      plugin.selectPackage, plugin.selectAll, plugin.packageUnavailable,
    ]) {
      expect(text.toLowerCase()).toContain(noun);
    }
    expect(plugin.type).toEqual({ skill: 'Skill', agent: 'Agent', command });
    expect(forge.itemsPrefill.kind).toMatchObject(plugin.type);
    for (const label of Object.values(plugin.type)) {
      expect(page.noAssets.toLowerCase()).toContain(label.toLowerCase());
    }
  });

  it('keeps plugin details, counts and selection actions available in every locale', () => {
    for (const [locale, { plugin }] of Object.entries(localeCatalogs)) {
      for (const text of [plugin.details, plugin.search, plugin.all, plugin.noMatches, plugin.done, plugin.forget]) {
        expect(text, locale).toMatch(/\S/);
      }
      for (const text of [plugin.openDetails, plugin.selectPackage]) {
        expect(placeholdersOf(text), locale).toEqual(['{{name}}']);
      }
      for (const text of [plugin.summaryTotal, plugin.assetCount, plugin.showNext]) {
        expect(placeholdersOf(text), locale).toEqual(['{{count}}']);
      }
      expect(placeholdersOf(plugin.packageSelection), locale).toEqual(['{{selected}}', '{{total}}']);
      expect(plugin, locale).not.toHaveProperty('showRemaining');
      expect(plugin, locale).not.toHaveProperty('collapse');
    }
  });

  it('keeps placeholders identical to zh-CN for every key', () => {
    const mismatches: string[] = [];
    for (const [key, sourceText] of source) {
      const expected = placeholdersOf(sourceText).join('|');
      for (const [locale, catalog] of localized) {
        const actual = placeholdersOf(catalog.get(key) ?? '').join('|');
        if (actual !== expected) mismatches.push(`${locale} ${key}`);
      }
    }
    expect(mismatches).toEqual([]);
  });

  it('keeps reserved English terms when zh-CN keeps them', () => {
    const violations: string[] = [];
    for (const [key, sourceText] of source) {
      const required = reservedTerms.filter((term) => term.matches(sourceText));
      if (required.length === 0) continue;
      for (const [locale, catalog] of localized) {
        const text = catalog.get(key) ?? '';
        for (const term of required) {
          if (!term.matches(text)) violations.push(`${locale} ${key} missing ${term.name}`);
        }
      }
    }
    expect(violations).toEqual([]);
  });
});
