const assert = require('node:assert/strict');
const test = require('node:test');
const { mergeProviders, readSources } = require('../resources/dsh-acp-profiles.cjs');

function merge(active, desktop, web) {
  const warnings = [];
  const sources = [['desktop', desktop], ['web', web]];
  const providers = mergeProviders(active, sources, () => {}, (code, params) => warnings.push({ code, params }));
  return { providers, warnings };
}

test('ACP wins by route, matching definitions coalesce and conflicting routes are isolated', () => {
  const route = { apiKeyEnv: 'MOCK_A', baseURL: 'http://localhost/a', models: [{ id: 'same' }] };
  const reordered = { models: route.models, baseURL: route.baseURL, apiKeyEnv: route.apiKeyEnv };
  const other = { ...route, apiKeyEnv: 'MOCK_B' };
  const active = { existing: route };
  const { providers, warnings } = merge(active,
    { existing: other, shared: route, byKey: route, byUrl: route, first: route },
    { existing: other, shared: reordered, byKey: other, byUrl: { ...route, baseURL: 'http://localhost/b' }, second: other });
  assert.deepEqual(providers, { existing: route, shared: route, first: route, second: other });
  assert.deepEqual(warnings.map(w => w.params.provider), ['byKey', 'byUrl']);
  assert.ok(warnings.every(w => w.code === 'dsh.provider-conflict' && !JSON.stringify(w).includes('MOCK')));
  assert.deepEqual(active, { existing: route });
});

test('invalid entries and executable expressions cannot enter the active profile', () => {
  const invalid = { baseURL: { __jsExpr: 'shouldNeverRun()' } };
  const { providers, warnings } = merge({}, { invalid, empty: null }, { valid: { models: [] } });
  assert.deepEqual(providers, { valid: { models: [] } });
  assert.deepEqual(warnings.map(w => w.code), ['dsh.provider-invalid', 'dsh.provider-invalid']);
});

test('existing native adapters take precedence and valid additions are validated together', () => {
  const calls = [];
  const warnings = [];
  const routes = { native: {}, one: {}, two: {} };
  const merged = mergeProviders({}, [['desktop', routes]], group => calls.push(Object.keys(group)),
    (code, params) => warnings.push({ code, params }), new Set(['native']));
  assert.deepEqual(merged, { one: {}, two: {} });
  assert.deepEqual(calls, [['one', 'two']]);
  assert.deepEqual(warnings, []);
});

test('missing or unreadable profile is independent and the next launch rereads both native paths', () => {
  const reads = [];
  const warnings = [];
  let current;
  const boot = {
    PROFILE_PATCH_FILENAME: 'cordis.patch.yml',
    resolveProfileDir: (profile, home) => require('node:path').join(home, 'profiles', profile),
    loadOptionalPatches(_name, file) {
      const profile = require('node:path').basename(require('node:path').dirname(file));
      reads.push(profile);
      if (profile === 'desktop') throw Error('private content');
      return current;
    },
    composeEntries: ([[seed], overrides]) => [{ ...seed.insert[0], ...overrides.at(-1) }],
  };
  const load = () => Object.fromEntries(readSources(boot, '/home', (code, params) => warnings.push({ code, params })));
  assert.deepEqual(load(), { web: {} });
  current = [{ id: 'llm-pi-ai', config: { providers: { added: {} } } }, { id: 'ui', config: { providers: { ignored: {} } } }];
  assert.deepEqual(load(), { web: { added: {} } });
  current = [{ id: 'llm-pi-ai', disabled: true, config: { providers: { added: {} } } }];
  assert.deepEqual(load(), { web: {} });
  assert.deepEqual(reads, ['desktop', 'web', 'desktop', 'web', 'desktop', 'web']);
  assert.ok(warnings.every(w => w.code === 'dsh.profile-unreadable' && w.params.profile === 'desktop'));
});
