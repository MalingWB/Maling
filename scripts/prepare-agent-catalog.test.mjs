import assert from 'node:assert/strict';
import test from 'node:test';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, mkdtemp, readFile, readdir, rm, stat, utimes, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import lock from 'proper-lockfile';

import {
  ACP_REGISTRY_URL, AgentCatalogFetchError, BUILTIN_AGENT_IDS, SimulatedPublicationCrash,
  buildAgentCatalog, generateAgentCatalog,
  recoverAgentCatalogPublication,
} from './prepare-agent-catalog.mjs';

function registryFixture(version = '0.73.0') {
  return { version, agents: BUILTIN_AGENT_IDS.map((id) => ({
    id, version: id === 'cursor' ? '2026.11.22' : version,
    name: id,
    description: id,
    icon: `https://icons.example/${id}.svg`,
    distribution: { npx: { package: `@example/${id}@${version}`, args: ['--acp'] } },
  })) };
}

function officialPolicy(extra = {}) {
  return {
    ...extra,
    validatedVersions: Object.fromEntries(BUILTIN_AGENT_IDS.map((id) => [id, '0.73.0'])),
  };
}

test('names the CodeBuddy CLI integration independently of WorkBuddy Desktop', () => {
  const { agents } = buildAgentCatalog(registryFixture(), 'fixed', officialPolicy());
  const cli = agents.find(({ id }) => id === 'codebuddy-code');
  assert.equal(cli.label, 'CodeBuddy Code');
  assert.equal(cli.localLaunch.command, 'codebuddy');
  assert.deepEqual(cli.compatibleAgentDirs, []);
  assert.equal(agents.some(({ id }) => id === 'workbuddy'), false);
});

test('preserves zero-padded Registry versions and rejects malformed release versions', () => {
  const registry = registryFixture();
  const goose = registry.agents.find(({ id }) => id === 'goose');
  for (const version of ['2026.12.02', '001.02.003', '1.2.3-rc.1+build']) {
    goose.version = version;
    const { agents } = buildAgentCatalog(registry, 'fixed', officialPolicy());
    const entry = agents.find(({ id }) => id === goose.id);
    assert.equal(entry.version, version);
    assert.equal(entry.provenance.validatedVersion, '0.73.0');
  }
  for (const version of [undefined, null, 73, '', 'latest', '2026.12', '2026.12.02.1', ' 2026.12.02 ', '001.02.003\n']) {
    goose.version = version;
    assert.throws(() => buildAgentCatalog(registry, 'fixed', officialPolicy()), /goose.*version/i);
  }
});

test('local pins override both executable version and metadata without changing registry', () => {
  const registry = registryFixture();
  const before = structuredClone(registry);
  const catalog = buildAgentCatalog(registry, 'fixed', officialPolicy({
    versionPins: { 'claude-acp': '0.72.0' },
  }));
  const claude = catalog.agents.find((agent) => agent.id === 'claude-acp');
  assert.equal(claude.version, '0.72.0');
  assert.deepEqual(claude.provenance, {
    sourceKind: 'official-registry',
    integrationOrigin: 'official',
    validatedVersion: '0.73.0',
  });
  assert.deepEqual(claude.args, ['-y', '@example/claude-acp@0.72.0', '--acp']);
  assert.equal(catalog.agents.find((agent) => agent.id === 'codex-acp').version, '0.73.0');
  assert.deepEqual(registry, before);
});

test('invalid pins fail explicitly instead of silently following registry', () => {
  for (const version of [-1, '', 'latest', '^0.72.0', '0.72', null, 'v0.72.0', '2026.12.02']) {
    assert.throws(() => buildAgentCatalog(registryFixture(), 'fixed', officialPolicy({
      versionPins: { 'claude-acp': version },
    })), /version/i);
  }
  assert.throws(() => buildAgentCatalog(registryFixture(), 'fixed', officialPolicy({
    versionPins: { typo: '0.72.0' },
  })), /unknown/i);
  assert.throws(() => buildAgentCatalog(registryFixture(), 'fixed', officialPolicy({
    versionPins: { cursor: '0.72.0' },
  })), /npx/i);
});

test('pins support unscoped packages and preserve arguments and environment', () => {
  const registry = registryFixture();
  const agent = registry.agents.find((entry) => entry.id === 'pi-acp');
  agent.distribution.npx = { package: 'pi-acp@latest', args: ['--acp'], env: { EXAMPLE: 'value' } };
  const result = buildAgentCatalog(registry, 'fixed', officialPolicy({
    versionPins: { 'pi-acp': '1.0.0-beta.1' },
  }))
    .agents.find((entry) => entry.id === 'pi-acp');
  assert.deepEqual(result.args, ['-y', 'pi-acp@1.0.0-beta.1', '--acp']);
  assert.deepEqual(result.env, { EXAMPLE: 'value' });
});

test('policy rejects malformed maps and non-registry distributions', () => {
  for (const policy of [null, [], { versionPin: {} }, { versionPins: null }, { versionPins: [] }]) {
      const candidate = policy && !Array.isArray(policy) ? officialPolicy(policy) : policy;
      assert.throws(() => buildAgentCatalog(registryFixture(), 'fixed', candidate));
  }
  const registry = registryFixture();
  registry.agents[0].distribution = {};
  assert.throws(() => buildAgentCatalog(registry, 'fixed', officialPolicy({
    versionPins: { 'claude-acp': '0.72.0' },
  })), /npx/);
  registry.agents[0].distribution = { npx: { package: 'https://example.com/agent.tgz' } };
  assert.throws(() => buildAgentCatalog(registry, 'fixed', officialPolicy({
    versionPins: { 'claude-acp': '0.72.0' },
  })), /registry package/);
});

test('launch overrides append adapter arguments without changing registry source', () => {
  const registry = registryFixture();
  const before = structuredClone(registry);
  const catalog = buildAgentCatalog(registry, 'fixed', officialPolicy({
    launchOverrides: {
      'claude-acp': {
        extraArgs: ['--settings', '{"security":{"auth":{"selectedType":"qoder-browser"}}}'],
        localCommand: 'claude-local',
        installedCommand: 'claude-local',
      },
    },
  }));
  const claude = catalog.agents.find((agent) => agent.id === 'claude-acp');
  assert.deepEqual(claude.args, [
    '-y', '@example/claude-acp@0.73.0', '--acp',
    '--settings', '{"security":{"auth":{"selectedType":"qoder-browser"}}}',
  ]);
  assert.deepEqual(claude.localLaunch, {
    command: 'claude-local',
    args: ['--acp', '--settings', '{"security":{"auth":{"selectedType":"qoder-browser"}}}'],
  });
  assert.equal(claude.installedCommand, 'claude-local');
  assert.deepEqual(registry, before);
  assert.throws(() => buildAgentCatalog(registry, 'fixed', officialPolicy({
    launchOverrides: { unknown: { extraArgs: ['--x'] } },
  })), /unknown agent launch override/i);
  assert.throws(() => buildAgentCatalog(registry, 'fixed', officialPolicy({
    launchOverrides: { 'claude-acp': { command: 'unsafe' } },
  })), /unsupported field/i);
});

test('checked-in policy applies to the snapshot and future online versions', async () => {
  const policy = JSON.parse(await readFile(new URL('../configs/agent-catalog-policy.json', import.meta.url), 'utf8'));
  assert.deepEqual(policy.versionPins, {
    'claude-acp': '0.90.0',
    'codex-acp': '2.1.1',
    qoder: '1.1.86',
  });
  assert.equal(policy.validatedVersions.gemini, '0.66.0');
  assert.equal(policy.validatedVersions['qwen-code'], '0.26.6');
  assert.equal(policy.validatedVersions.qoder, '1.1.86');
  assert.deepEqual(policy.launchOverrides, {
    qoder: { localCommand: 'qodercli', installedCommand: 'qodercli' },
  });
  const localRaw = await readFile(new URL('../resources/acp-registry-local.json', import.meta.url), 'utf8');
  const localSupplement = JSON.parse(localRaw);
  const registry = JSON.parse(await readFile(new URL('../resources/acp-registry.snapshot.json', import.meta.url), 'utf8'));
  for (const version of ['0.73.0', '0.75.1']) {
    const claude = registry.agents.find((entry) => entry.id === 'claude-acp');
    claude.version = version;
    claude.distribution.npx.package = `@agentclientprotocol/claude-agent-acp@${version}`;
    const codex = registry.agents.find((entry) => entry.id === 'codex-acp');
    codex.version = version;
    codex.distribution.npx.package = `@agentclientprotocol/codex-acp@${version}`;
    const catalog = buildAgentCatalog(
      registry,
      'fixed',
      policy,
      localSupplement,
      createHash('sha256').update(localRaw).digest('hex'),
    );
    for (const agent of registry.agents.filter((entry) => BUILTIN_AGENT_IDS.includes(entry.id))) {
      const result = catalog.agents.find((entry) => entry.id === agent.id);
      const expected = policy.versionPins?.[agent.id] ?? agent.version;
      assert.equal(result.version, expected, agent.id);
      if (agent.distribution?.npx && result.command === 'npx') {
        assert.ok(result.args[1].endsWith(`@${expected}`), `${agent.id}: ${result.args[1]}`);
      }
    }
  }
});

test('filters the official registry to the curated catalog without GLM', () => {
  const agents = BUILTIN_AGENT_IDS.map((id) => ({
    id,
    name: id,
    version: id === 'cursor' ? '2026.11.22' : '1.0.0',
    description: id,
    icon: `https://example.com/${id}.svg`,
    distribution: { npx: { package: `${id}@1.0.0`, args: ['--acp'] } },
  }));
  const catalog = buildAgentCatalog({ version: '1.0.0', agents }, '2026-08-07T00:00:00.000Z', officialPolicy());

  assert.deepEqual(catalog.agents.map((agent) => agent.id), BUILTIN_AGENT_IDS);
  assert.equal(catalog.agents.some((agent) => agent.id.includes('glm')), false);
  assert.equal(catalog.agents.find((agent) => agent.id === 'amp-acp').primaryAgentDir, '.agents');
  assert.deepEqual(catalog.agents.find((agent) => agent.id === 'amp-acp').compatibleAgentDirs, ['.claude']);
  assert.equal(catalog.agents.find((agent) => agent.id === 'claude-acp').supportsSystemPrompt, true);
  const kimi = catalog.agents.find((agent) => agent.id === 'kimi');
  assert.equal(kimi.primaryAgentDir, '.kimi-code');
  assert.deepEqual(kimi.compatibleAgentDirs, ['.agents']);
  assert.equal(kimi.supportsSystemPrompt, false);
  const pi = catalog.agents.find((agent) => agent.id === 'pi-acp');
  assert.equal(pi.command, 'npx');
  assert.deepEqual(pi.args, ['-y', 'pi-acp@1.0.0', '--acp']);
  assert.equal(pi.primaryAgentDir, '.pi/agent');
  assert.equal(pi.projectPrimaryAgentDir, '.pi');
  assert.deepEqual(pi.compatibleAgentDirs, ['.agents']);
  assert.equal(pi.supportsSystemPrompt, false);
  assert.equal(pi.supportsExternalSessionSync, false);
  assert.equal(catalog.schemaVersion, 2);
  const claude = catalog.agents.find((agent) => agent.id === 'claude-acp');
  assert.equal(claude.version, '1.0.0');
  assert.equal(claude.provenance.validatedVersion, '0.73.0');
  assert.equal(catalog.source.officialRegistry.url, 'https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json');
  assert.match(catalog.source.localSupplement.sha256, /^[a-f0-9]{64}$/);
  assert.deepEqual(
    catalog.agents.map((agent) => agent.excludedPlatforms),
    BUILTIN_AGENT_IDS.map((id) => (id === 'qoder' ? [{ os: 'windows', arch: 'aarch64' }] : [])),
  );
});

test('checked-in catalog pins Qoder and defines the local DeepSeek and ZCode launches', async () => {
  const policy = JSON.parse(await readFile(new URL('../configs/agent-catalog-policy.json', import.meta.url), 'utf8'));
  const localRaw = await readFile(new URL('../resources/acp-registry-local.json', import.meta.url), 'utf8');
  const bundled = JSON.parse(await readFile(new URL('../resources/agent-catalog.json', import.meta.url), 'utf8'));
  const localDigest = createHash('sha256').update(localRaw).digest('hex');
  assert.equal(bundled.source.localSupplement.sha256, localDigest);
  const registry = JSON.parse(await readFile(new URL('../resources/acp-registry.snapshot.json', import.meta.url), 'utf8'));
  const qoderRegistry = registry.agents.find((entry) => entry.id === 'qoder');
  const registryQoderVersion = String(qoderRegistry.version);
  qoderRegistry.version = '9.9.9';
  qoderRegistry.distribution.npx.package = '@qoder-ai/qodercli@9.9.9';
  const catalog = buildAgentCatalog(
    registry,
    'fixed',
    policy,
    JSON.parse(localRaw),
    localDigest,
  );

  const qoder = catalog.agents.find((agent) => agent.id === 'qoder');
  assert.equal(qoder.version, '1.1.86');
  assert.notEqual(registryQoderVersion, '9.9.9');
  assert.deepEqual(qoder.provenance, {
    sourceKind: 'official-registry',
    integrationOrigin: 'official',
    validatedVersion: '1.1.86',
  });
  assert.deepEqual(qoder.args, ['-y', '@qoder-ai/qodercli@1.1.86', '--acp']);
  assert.deepEqual(qoder.localLaunch, { command: 'qodercli', args: ['--acp'] });
  assert.equal(qoder.installedCommand, 'qodercli');
  assert.equal(qoder.primaryAgentDir, '.qoder');
  assert.deepEqual(qoder.compatibleAgentDirs, ['.agents']);
  assert.deepEqual(qoder.excludedPlatforms, [{ os: 'windows', arch: 'aarch64' }]);

  const deepseek = catalog.agents.find((agent) => agent.id === 'deepseek-harness');
  assert.deepEqual(deepseek.provenance, {
    sourceKind: 'local-supplement',
    integrationOrigin: 'official',
    validatedVersion: '0.2.1-rc.2',
  });
  assert.equal(deepseek.version, '0.2.1-rc.2');
  assert.equal(deepseek.command, 'dsh');
  assert.deepEqual(deepseek.args, ['--profile', 'acp']);
  assert.equal(deepseek.localLaunch, null);
  assert.equal(deepseek.installedCommand, null);
  assert.equal(deepseek.primaryAgentDir, '.dsh');
  assert.deepEqual(deepseek.compatibleAgentDirs, ['.agents']);
  assert.deepEqual(deepseek.excludedPlatforms, []);

  const zcode = catalog.agents.find((agent) => agent.id === 'zcode-acp');
  assert.deepEqual(zcode.provenance, {
    sourceKind: 'local-supplement',
    integrationOrigin: 'community-adapter',
    validatedVersion: '0.84.1',
  });
  assert.equal(zcode.version, '0.84.1');
  assert.equal(zcode.command, 'npx');
  assert.deepEqual(zcode.args, ['-y', '--ignore-scripts', `zcode-acp-server@${zcode.provenance.validatedVersion}`]);
  assert.deepEqual(zcode.localLaunch, { command: 'zcode-acp-server', args: [] });
  assert.equal(zcode.installedCommand, 'zcode-acp-server');
  assert.equal(zcode.primaryAgentDir, '.zcode');
  assert.equal(zcode.projectPrimaryAgentDir, '.agents');
  assert.deepEqual(zcode.compatibleAgentDirs, ['.agents']);
  assert.deepEqual(zcode.excludedPlatforms, []);
});

test('official Cursor candidate versions must be exact calendar dates', async () => {
  const cases = JSON.parse(await readFile(new URL('../tests/fixtures/cursor-candidate-versions.json', import.meta.url), 'utf8'));
  const registry = registryFixture();
  const cursor = registry.agents.find(({ id }) => id === 'cursor');
  for (const version of cases.valid) {
    cursor.version = version;
    const result = buildAgentCatalog(registry, 'fixed', officialPolicy());
    assert.equal(result.agents.find(({ id }) => id === 'cursor').version, version);
  }
  for (const version of cases.invalid) {
    cursor.version = version;
    assert.throws(() => buildAgentCatalog(registry, 'fixed', officialPolicy()), /cursor.*version/i, JSON.stringify(version));
  }
});

test('publication accepts a Cursor date without treating it as validation evidence or accepting impossible dates', async () => {
  const root = await createGenerationRoot();
  try {
    const registry = registryFixture();
    const cursor = registry.agents.find(({ id }) => id === 'cursor');
    cursor.version = '2026.12.02';
    await generateAgentCatalog({ repoRoot: root, ...generationFetchers(registry) });
    const before = await officialState(root);
    const published = JSON.parse(before.catalog).agents.find(({ id }) => id === 'cursor');
    assert.equal(published.command, 'cursor-agent');
    assert.deepEqual(published.args, ['acp']);
    assert.equal(published.version, '2026.12.02');
    assert.equal(published.provenance.validatedVersion, '0.73.0');
    cursor.version = '2026.11.31';
    await assert.rejects(() => generateAgentCatalog({ repoRoot: root, ...generationFetchers(registry) }), /cursor.*version/i);
    assert.deepEqual(await officialState(root), before);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('zero-padded candidate versions are not pins or validation evidence', () => {
  const version = '2026.12.02';
  const policy = officialPolicy();
  policy.validatedVersions.cursor = version;
  assert.throws(() => buildAgentCatalog(registryFixture(), 'fixed', policy), /cursor.*validated version.*validatedVersion.*"2026\.12\.02"/);
  assert.throws(() => buildAgentCatalog(registryFixture(), 'fixed', officialPolicy({
    versionPins: { 'claude-acp': version },
  })), /version pin/i);
});

test('official registry versions cannot silently become validation evidence', () => {
  const invalid = officialPolicy();
  invalid.validatedVersions['claude-acp'] = null;
  assert.throws(
    () => buildAgentCatalog(registryFixture(), 'fixed', invalid),
    /validated version/,
  );
});

test('every official catalog entry requires explicit validation evidence', () => {
  for (const id of BUILTIN_AGENT_IDS) {
    const policy = officialPolicy();
    delete policy.validatedVersions[id];
    assert.throws(
      () => buildAgentCatalog(registryFixture(), 'fixed', policy),
      /validated version/i,
      id,
    );
  }
});

test('validated versions must match the Rust semantic version contract', () => {
  for (const version of ['', null, 73, 'latest', '^0.73.0', 'v0.73.0', ' 0.73.0 ']) {
    const policy = officialPolicy();
    policy.validatedVersions.qoder = version;
    assert.throws(
      () => buildAgentCatalog(registryFixture(), 'fixed', policy),
      /validated version/i,
      String(version),
    );
  }
  const policy = officialPolicy();
  policy.validatedVersions.qoder = '0.73.0-rc.1+validated.2';
  assert.equal(
    buildAgentCatalog(registryFixture(), 'fixed', policy).agents.find((agent) => agent.id === 'qoder')
      .provenance.validatedVersion,
    '0.73.0-rc.1+validated.2',
  );
});

test('local supplement entries carry provenance and typed platform exclusions', async (t) => {
  const registry = registryFixture();
  registry.agents = registry.agents.filter((agent) => agent.id !== 'pi-acp');
  const local = {
    agents: [{
      id: 'pi-acp',
      label: 'Local Pi',
      version: '0.2.1-rc.2',
      provenance: {
        sourceKind: 'local-supplement',
        integrationOrigin: 'official',
        validatedVersion: '0.2.1-rc.2',
      },
      description: 'fixture',
      iconUrl: 'https://icons.example/deepseek-harness.svg',
      command: 'pi-acp-local',
      args: ['--acp'],
      primaryAgentDir: '.pi/agent',
      compatibleAgentDirs: ['.agents'],
    }],
  };
  const policy = officialPolicy();
  delete policy.validatedVersions['pi-acp'];
  const digest = createHash('sha256').update(JSON.stringify(local)).digest('hex');
  const catalog = buildAgentCatalog(registry, 'fixed', policy, local, digest);
  const agent = catalog.agents.find((entry) => entry.id === 'pi-acp');

  assert.equal(agent.provenance.sourceKind, 'local-supplement');
  assert.equal(agent.provenance.validatedVersion, '0.2.1-rc.2');
  assert.equal(catalog.source.localSupplement.sha256, digest);
  assert.throws(() => buildAgentCatalog(registry, 'fixed', policy, {
    agents: [{ ...local.agents[0], excludedPlatforms: [{ os: 'win32', arch: 'arm64' }] }],
  }, digest), /invalid platform selector/);
  assert.throws(() => buildAgentCatalog(registryFixture(), 'fixed', officialPolicy(), {
    agents: [{ ...local.agents[0], id: 'claude-acp' }],
  }, digest), /both official Registry and local supplement/);

  await t.test('rejects validation evidence in both the policy and local supplement', () => {
    assert.throws(
      () => buildAgentCatalog(registry, 'fixed', officialPolicy(), local, digest),
      /local.*validated version|validated version.*local/i,
    );
  });
  for (const version of [undefined, null, '', 73, 'latest', 'v0.2.1', ' 0.2.1 ', '2026.12.02']) {
    await t.test(`rejects local validated version ${String(version)}`, () => {
      const invalid = structuredClone(local);
      invalid.agents[0].version = version;
      invalid.agents[0].provenance.validatedVersion = version;
      assert.throws(
        () => buildAgentCatalog(registry, 'fixed', policy, invalid, digest),
        /provenance|validated version/i,
      );
    });
  }
});

test('fails rather than silently publishing an incomplete catalog', () => {
  assert.throws(
    () => buildAgentCatalog({ version: '1.0.0', agents: [] }),
    /missing required agents/,
  );
});

test('catalog describes installed ACP commands independently of npm launchers', () => {
  const catalog = buildAgentCatalog(registryFixture(), 'fixed', officialPolicy());
  for (const [id, command] of [
    ['claude-acp', 'claude-agent-acp'], ['codex-acp', 'codex-acp'],
    ['gemini', 'gemini'], ['codebuddy-code', 'codebuddy'],
    ['qwen-code', 'qwen'], ['pi-acp', 'pi-acp'],
  ]) {
    const agent = catalog.agents.find((entry) => entry.id === id);
    assert.deepEqual(agent.localLaunch, { command, args: ['--acp'] });
  }
  assert.equal(catalog.agents.find((entry) => entry.id === 'claude-acp').installedCommand, 'claude');
  assert.equal(catalog.agents.find((entry) => entry.id === 'codex-acp').installedCommand, 'codex');
  assert.equal(catalog.agents.find((entry) => entry.id === 'pi-acp').installedCommand, 'pi');
  assert.equal(catalog.agents.find((entry) => entry.id === 'cursor').localLaunch, null);
});

test('retries a transient registry request before publishing the catalog', async () => {
  const root = await createGenerationRoot();
  let registryAttempts = 0;
  try {
    const registry = registryFixture();
    const catalog = await generateAgentCatalog({
      repoRoot: root,
      retrySleep: async () => {},
      fetchJson: async (url) => {
        if (url.endsWith('/registry.json') && registryAttempts++ === 0) {
          throw new TypeError('fetch failed');
        }
        if (url.endsWith('/registry.json')) return registry;
        return { version: decodeURIComponent(url.split('/').pop()) };
      },
    });

    assert.equal(catalog.agents.length, BUILTIN_AGENT_IDS.length);
    assert.equal(registryAttempts, 2);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('exhausted catalog requests identify the stage, URL and attempt count', async () => {
  const root = await createGenerationRoot();
  let registryAttempts = 0;
  try {
    await assert.rejects(
      () => generateAgentCatalog({
        repoRoot: root,
        retrySleep: async () => {},
        fetchJson: async () => {
          registryAttempts += 1;
          throw new TypeError('fetch failed');
        },
      }),
      (error) => {
        assert.ok(error instanceof AgentCatalogFetchError);
        assert.equal(error.code, 'AGENT_CATALOG_FETCH_FAILED');
        assert.equal(error.stage, 'registry');
        assert.equal(error.url, ACP_REGISTRY_URL);
        assert.equal(error.attempts, 3);
        assert.match(error.message, /fetch failed/);
        return true;
      },
    );
    assert.equal(registryAttempts, 3);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

async function createGenerationRoot(policy = officialPolicy()) {
  const root = await mkdtemp(join(tmpdir(), 'gold-band-agent-catalog-test-'));
  await mkdir(join(root, 'resources'), { recursive: true });
  await mkdir(join(root, 'configs'), { recursive: true });
  await writeFile(join(root, 'configs', 'agent-catalog-policy.json'), JSON.stringify(policy));
  await writeFile(join(root, 'resources', 'acp-registry-local.json'), '{"agents":[]}');
  const iconDir = join(root, 'web', 'public', 'agent-icons');
  await mkdir(iconDir, { recursive: true });
  const { agents } = buildAgentCatalog(registryFixture(), undefined, policy);
  for (const { iconKey } of agents) {
    await writeFile(join(iconDir, `${iconKey}.svg`), `<svg xmlns="http://www.w3.org/2000/svg"><title>${iconKey}</title></svg>`);
  }
  return root;
}

function generationFetchers(registry = registryFixture()) {
  return {
    fetchJson: async (url) => {
      if (url.endsWith('/registry.json')) return registry;
      const version = decodeURIComponent(url.split('/').pop());
      return { version };
    },
  };
}

const LOCK_TARGET = 'resources/.agent-catalog-generation';

test('catalog lock errors surface at both entry points without entering the critical section', async (t) => {
  const root = await mkdtemp(join(tmpdir(), 'gold-band-lock-test-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const target = join(root, LOCK_TARGET);
  const entries = [
    (lockTimeoutMs) => generateAgentCatalog({ repoRoot: root, offline: true, lockTimeoutMs }),
    (lockTimeoutMs) => recoverAgentCatalogPublication(root, { lockTimeoutMs }),
  ];

  // A missing parent is a real mkdir failure, even when waiting for a busy lock is allowed.
  for (const run of entries) {
    for (const invalid of [-1, Infinity, NaN]) await assert.rejects(run(invalid), RangeError);
    await assert.rejects(run(200), { code: 'ENOENT', syscall: 'mkdir', path: target + '.lock' });
  }
  await mkdir(join(root, 'resources'));
  const release = await lock(target, { realpath: false });
  try {
    for (const run of entries) {
      for (const timeoutMs of [0, 25]) {
        await assert.rejects(run(timeoutMs), (error) => {
          assert.equal(error.code, 'AGENT_CATALOG_LOCK_TIMEOUT');
          assert.equal(error.timeoutMs, timeoutMs);
          assert.equal(error.cause?.code, 'ELOCKED');
          return true;
        });
        assert.ok(await lock.check(target, { realpath: false }), 'the owner must keep its lock');
      }
    }
  } finally {
    await release();
  }
  // Reclaim a stale lock left behind by a terminated process in the first attempt.
  await mkdir(target + '.lock');
  const stale = new Date(Date.now() - 60_000);
  await utimes(target + '.lock', stale, stale);
  assert.equal(await recoverAgentCatalogPublication(root, { lockTimeoutMs: 0 }), false);
  assert.equal(await lock.check(target, { realpath: false }), false);
});

test('catalog refresh releases the publication lock for Registry and npm requests', async (t) => {
  const root = await initializeGenerationRoot(officialPolicy({ versionPins: { 'claude-acp': '0.72.0' } }));
  t.after(() => rm(root, { recursive: true, force: true }));
  const { fetchJson } = generationFetchers();
  const requests = [];
  await generateAgentCatalog({
    repoRoot: root, networkMaxAttempts: 1,
    fetchJson: async (url) => {
      requests.push(url);
      assert.equal(await lock.check(join(root, LOCK_TARGET), { realpath: false }), false);
      assert.equal(await recoverAgentCatalogPublication(root, { lockTimeoutMs: 0 }), false);
      return fetchJson(url);
    },
  });
  assert.equal(requests.length, 2);
});

test('a late catalog refresh cannot overwrite inputs changed before publication', async (t) => {
  for (const [file, hook] of [
    ['resources/acp-registry.snapshot.json', 'afterRegistryFetch'],
    ['configs/agent-catalog-policy.json', 'afterRegistryFetch'],
    ['resources/acp-registry-local.json', 'beforeCatalogValidation'],
    ['resources/agent-catalog.json', 'beforeCatalogValidation'],
  ]) {
    await t.test(file, async (t) => {
      const root = await initializeGenerationRoot();
      t.after(() => rm(root, { recursive: true, force: true }));
      const path = join(root, file);
      const newer = file.endsWith('snapshot.json')
        ? JSON.stringify(registryFixture('0.76.0'))
        : (await readFile(path, 'utf8')) + '\n';
      let edited;
      await assert.rejects(generateAgentCatalog({
        repoRoot: root,
        ...generationFetchers(registryFixture('0.75.0')),
        hooks: {
          [hook]: async () => {
            await writeFile(path, newer);
            edited = await officialState(root);
          },
        },
      }), { code: 'AGENT_CATALOG_INPUT_CHANGED', path });
      assert.equal(await readFile(path, 'utf8'), newer);
      assert.deepEqual(await officialState(root), edited);
      assert.equal(await recoverAgentCatalogPublication(root), false);
    });
  }
});

test('catalog refresh recovers an interrupted publisher on re-entry after fetching', async (t) => {
  const root = await initializeGenerationRoot();
  t.after(() => rm(root, { recursive: true, force: true }));
  const catalog = await generateAgentCatalog({
    repoRoot: root,
    ...generationFetchers(registryFixture('0.75.0')),
    hooks: {
      afterRegistryFetch: () => assert.rejects(generateAgentCatalog({
        repoRoot: root, lockTimeoutMs: 0,
        ...generationFetchers(registryFixture('0.74.0')),
        hooks: { afterReplace: () => { throw new SimulatedPublicationCrash(); } },
      }), SimulatedPublicationCrash),
    },
  });
  assert.equal(catalog.source.officialRegistry.registryVersion, '0.75.0');
  assert.equal(JSON.parse((await officialState(root)).snapshot).version, '0.75.0');
  assert.equal(await recoverAgentCatalogPublication(root), false);
  assert.equal((await readdir(join(root, 'resources'))).some(name => name.includes('.catalog-')), false);
});

test('concurrent catalog generations serialize recovery and publication', async () => {
  const root = await initializeGenerationRoot();
  try {
    const fetchers = generationFetchers(registryFixture('0.74.0'));
    let signalFirst;
    const firstEntered = new Promise(resolve => { signalFirst = resolve; });
    let releaseFirst;
    const firstGate = new Promise(resolve => { releaseFirst = resolve; });
    let secondFetches = 0;
    const first = generateAgentCatalog({
      repoRoot: root,
      ...fetchers,
      hooks: {
        beforeReplace: async () => {
          signalFirst();
          await firstGate;
        },
      },
    });
    await firstEntered;
    const second = generateAgentCatalog({
      repoRoot: root,
      fetchJson: async (url) => {
        secondFetches += 1;
        return fetchers.fetchJson(url);
      },
    });
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(secondFetches, 0, 'second generation must wait for the active publication lock');
    releaseFirst();
    const [firstCatalog, secondCatalog] = await Promise.all([first, second]);
    assert.equal(secondFetches, 1);
    assert.equal(firstCatalog.source.officialRegistry.registryVersion, '0.74.0');
    assert.equal(secondCatalog.source.officialRegistry.registryVersion, '0.74.0');
    const resources = await readdir(join(root, 'resources'));
    assert.equal(resources.some(name => name.endsWith('.lock')), false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

async function officialState(root) {
  const iconDir = join(root, 'web', 'public', 'agent-icons');
  const readOptional = async (path) => readFile(path, 'utf8').catch((error) => {
    if (error.code === 'ENOENT') return null;
    throw error;
  });
  const iconNames = (await readdir(iconDir).catch((error) => {
    if (error.code === 'ENOENT') return [];
    throw error;
  })).filter((name) => name.endsWith('.svg')).sort();
  return {
    snapshot: await readOptional(join(root, 'resources', 'acp-registry.snapshot.json')),
    catalog: await readOptional(join(root, 'resources', 'agent-catalog.json')),
    icons: await Promise.all(iconNames.map(async (name) => [
      name,
      await readFile(join(iconDir, name), 'utf8'),
    ])),
  };
}

async function initializeGenerationRoot(policy = officialPolicy()) {
  const root = await createGenerationRoot(policy);
  await generateAgentCatalog({ repoRoot: root, ...generationFetchers() });
  return root;
}

test('refreshing identical Agent entries preserves the embedded catalog until an input changes', async () => {
  const root = await createGenerationRoot();
  const catalogPath = join(root, 'resources', 'agent-catalog.json');
  const snapshotPath = join(root, 'resources', 'acp-registry.snapshot.json');
  const originalEpoch = process.env.SOURCE_DATE_EPOCH;
  try {
    process.env.SOURCE_DATE_EPOCH = '1735689600';
    const before = await generateAgentCatalog({ repoRoot: root, ...generationFetchers() });
    delete process.env.SOURCE_DATE_EPOCH;
    const initialMtime = new Date('2025-01-01T00:00:00Z');
    await utimes(catalogPath, initialMtime, initialMtime);
    await utimes(snapshotPath, initialMtime, initialMtime);
    const catalogMtime = (await stat(catalogPath)).mtimeMs;
    const snapshotMtime = (await stat(snapshotPath)).mtimeMs;
    const unchanged = { afterReplace: (record) => assert.fail(`Unexpected replacement: ${record.target}`) };
    for (const options of [generationFetchers(), { offline: true }]) {
      const catalog = await generateAgentCatalog({ repoRoot: root, ...options });
      assert.deepEqual(catalog, before);
      await generateAgentCatalog({ repoRoot: root, ...options, hooks: unchanged });
      assert.equal((await stat(catalogPath)).mtimeMs, catalogMtime);
      assert.equal((await stat(snapshotPath)).mtimeMs, snapshotMtime);
    }

    const registry = registryFixture();
    registry.agents.push({ ...registry.agents[0], id: 'uncurated-agent' });
    await generateAgentCatalog({ repoRoot: root, ...generationFetchers(registry) });
    assert.equal(JSON.parse(await readFile(snapshotPath, 'utf8')).agents.at(-1).id, 'uncurated-agent');
    assert.equal((await stat(catalogPath)).mtimeMs, catalogMtime);

    const changed = await generateAgentCatalog({ repoRoot: root, ...generationFetchers(registryFixture('0.74.0')) });
    assert.equal(changed.source.officialRegistry.registryVersion, '0.74.0');
    assert.notEqual(changed.source.officialRegistry.fetchedAt, before.source.officialRegistry.fetchedAt);
    assert.notEqual((await stat(catalogPath)).mtimeMs, catalogMtime);

    process.env.SOURCE_DATE_EPOCH = '1704067200';
    const reproducible = await generateAgentCatalog({ repoRoot: root, offline: true });
    assert.equal(reproducible.source.officialRegistry.fetchedAt, '2024-01-01T00:00:00.000Z');
    assert.equal(reproducible.source.localSupplement.fetchedAt, '2024-01-01T00:00:00.000Z');
  } finally {
    if (originalEpoch === undefined) delete process.env.SOURCE_DATE_EPOCH;
    else process.env.SOURCE_DATE_EPOCH = originalEpoch;
    await rm(root, { recursive: true, force: true });
  }
});

test('online and offline refresh publish the same versioned Agent artwork', async () => {
  const root = await initializeGenerationRoot();
  try {
    const local = (await officialState(root)).icons;
    await generateAgentCatalog({ repoRoot: root, ...generationFetchers(registryFixture('0.75.1')) });
    assert.deepEqual((await officialState(root)).icons, local);
    await generateAgentCatalog({ repoRoot: root, offline: true });
    assert.deepEqual((await officialState(root)).icons, local);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('missing or invalid bundled artwork leaves published outputs unchanged', async (t) => {
  for (const localState of ['missing', 'invalid']) {
    await t.test(localState, async () => {
      const root = await initializeGenerationRoot();
      const iconPath = join(root, 'web', 'public', 'agent-icons', 'zcode-acp.svg');
      const fetchers = generationFetchers(registryFixture('0.75.1'));
      try {
        if (localState === 'missing') await rm(iconPath);
        else await writeFile(iconPath, '<html>invalid local icon</html>');
        const before = await officialState(root);
        await assert.rejects(
          () => generateAgentCatalog({ repoRoot: root, ...fetchers }),
          (error) => {
            assert.equal(error.code, 'AGENT_CATALOG_ICON_UNAVAILABLE');
            assert.equal(error.agentId, 'zcode-acp');
            assert.equal(error.iconPath, iconPath);
            assert.match(error.cause.message, localState === 'missing' ? /ENOENT/ : /standalone SVG/);
            return true;
          },
        );
        assert.deepEqual(await officialState(root), before);
      } finally {
        await rm(root, { recursive: true, force: true });
      }
    });
  }
});

test('catalog publication removes only icons managed by the previous catalog', async () => {
  const root = await initializeGenerationRoot();
  try {
    const stale = join(root, 'web', 'public', 'agent-icons', 'stale.svg');
    await writeFile(stale, '<svg>stale</svg>');
    const catalogPath = join(root, 'resources', 'agent-catalog.json');
    const previousCatalog = JSON.parse(await readFile(catalogPath, 'utf8'));
    const claude = previousCatalog.agents.find((agent) => agent.id === 'claude-acp');
    claude.iconKey = 'claude-legacy';
    await writeFile(catalogPath, `${JSON.stringify(previousCatalog, null, 2)}\n`);
    await copyFile(join(root, 'web', 'public', 'agent-icons', 'claude.svg'), join(root, 'web', 'public', 'agent-icons', 'claude-legacy.svg'));
    await generateAgentCatalog({ repoRoot: root, ...generationFetchers() });
    assert.equal((await readdir(join(root, 'web', 'public', 'agent-icons'))).includes('stale.svg'), true);
    assert.equal((await readdir(join(root, 'web', 'public', 'agent-icons'))).includes('claude-legacy.svg'), false);
    assert.equal((await officialState(root)).icons.length, BUILTIN_AGENT_IDS.length + 1);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('ordinary catalog generation failures leave official outputs byte-for-byte unchanged', async () => {
  const scenarios = [
    ['registry-fetch', { fetchJson: async () => { throw new Error('offline'); } }],
    ['npm-pin-validation', { hooks: { beforeNpmPinValidation: () => { throw new Error('pin unavailable'); } } }],
    ['icon-validation', { hooks: { beforeIconValidation: () => { throw new Error('invalid icon'); } } }],
    ['catalog-validation', { hooks: { beforeCatalogValidation: () => { throw new Error('invalid catalog'); } } }],
    ['official-replace', { hooks: { beforeReplace: () => { throw new Error('replace failed'); } } }],
  ];
  for (const [name, options] of scenarios) {
    const policy = name === 'npm-pin-validation' ? officialPolicy({
      versionPins: { 'claude-acp': '0.72.0' },
    }) : officialPolicy();
    const root = await initializeGenerationRoot(policy);
    try {
      const before = await officialState(root);
      await assert.rejects(
        () => generateAgentCatalog({ repoRoot: root, ...generationFetchers(registryFixture('0.74.0')), ...options }),
        /offline|unavailable|failed|invalid|svg/i,
        name,
      );
      assert.deepEqual(await officialState(root), before, name);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
});

const PUBLICATION_JOURNAL = 'resources/.agent-catalog-publish-journal.json';
const PUBLICATION_CHANGE_COUNT = 3; // Registry snapshot, catalog and removed icon.

test('a snapshot-only publication verifies all retained files before commit and after a crash', async (t) => {
  for (const scenario of ['missing-icon', 'missing-icon-after-crash', 'missing-catalog-after-crash']) {
    await t.test(scenario, async (t) => {
      const root = await initializeGenerationRoot();
      t.after(() => rm(root, { recursive: true, force: true }));
      const before = await officialState(root);
      const registry = registryFixture();
      registry.agents.push({ ...registry.agents[0], id: 'uncurated-agent' });
      const icon = join(root, 'web/public/agent-icons/claude.svg');
      const replacements = [];
      const publish = () => generateAgentCatalog({
        repoRoot: root,
        ...generationFetchers(registry),
        hooks: {
          afterReplace: async ({ target }) => {
            replacements.push(target);
            if (scenario === 'missing-icon') await rm(icon);
            else throw new SimulatedPublicationCrash();
          },
        },
      });
      if (scenario === 'missing-icon') {
        await assert.rejects(publish, /digest mismatch.*claude\.svg/);
      } else {
        await assert.rejects(publish, SimulatedPublicationCrash);
        if (scenario === 'missing-icon-after-crash') await rm(icon);
        else await rm(join(root, 'resources/agent-catalog.json'));
        assert.equal(await recoverAgentCatalogPublication(root), true);
      }
      assert.deepEqual(replacements, ['resources/acp-registry.snapshot.json']);
      assert.deepEqual(await officialState(root), before);
      assert.equal(await recoverAgentCatalogPublication(root), false);
    });
  }
});

test('publication and recovery preserve concurrent icon edits', async (t) => {
  for (const [stage, name] of [
    ['before-publication', 'claude.svg'],
    ['before-removal', 'claude-legacy.svg'],
    ['after-crash', 'claude.svg'],
    ['after-crash', 'claude-legacy.svg'],
  ]) {
    await t.test(`${name} ${stage}`, async (t) => {
      const root = await initializePublicationRoot();
      t.after(() => rm(root, { recursive: true, force: true }));
      const before = await officialState(root);
      const icon = join(root, 'web/public/agent-icons', name);
      const original = await readFile(icon);
      const edited = '<svg>concurrent edit</svg>';
      const publish = (hooks) => generateAgentCatalog({
        repoRoot: root, ...generationFetchers(registryFixture('0.74.0')), hooks,
      });
      if (stage === 'before-publication') {
        await assert.rejects(() => publish({
          beforeCatalogValidation: () => writeFile(icon, edited),
        }), /claude\.svg/);
        assert.equal(await readFile(icon, 'utf8'), edited);
        assert.equal(await recoverAgentCatalogPublication(root), false);
        return;
      }
      if (stage === 'before-removal') {
        await assert.rejects(() => publish({
          beforeReplace: async ({ operation }) => {
            if (operation === 'remove') await writeFile(icon, edited);
          },
        }), /claude-legacy\.svg/);
      } else {
        await assert.rejects(() => publish({
          afterReplace: () => { throw new SimulatedPublicationCrash(); },
        }), SimulatedPublicationCrash);
        await writeFile(icon, edited);
      }
      const evidence = await publicationEvidence(root);
      await assert.rejects(() => recoverAgentCatalogPublication(root), /recovery conflict/);
      assert.deepEqual(await publicationEvidence(root), evidence);
      assert.equal(await readFile(icon, 'utf8'), edited);
      await writeFile(icon, original);
      assert.equal(await recoverAgentCatalogPublication(root), true);
      assert.deepEqual(await officialState(root), before);
      assert.equal(await recoverAgentCatalogPublication(root), false);
    });
  }
});

async function initializePublicationRoot() {
  const root = await initializeGenerationRoot();
  const catalogPath = join(root, 'resources', 'agent-catalog.json');
  const catalog = JSON.parse(await readFile(catalogPath, 'utf8'));
  catalog.agents.find((agent) => agent.id === 'claude-acp').iconKey = 'claude-legacy';
  await writeFile(catalogPath, `${JSON.stringify(catalog, null, 2)}\n`);
  const icons = join(root, 'web', 'public', 'agent-icons');
  await copyFile(join(icons, 'claude.svg'), join(icons, 'claude-legacy.svg'));
  await writeFile(join(icons, 'unmanaged.svg'), '<svg>unmanaged</svg>');
  return root;
}

async function publicationEvidence(root, records) {
  const journal = await readFile(join(root, PUBLICATION_JOURNAL), 'utf8');
  const artifacts = {};
  for (const record of records ?? JSON.parse(journal).records) {
    for (const path of [record.temp, record.backup].filter(Boolean)) {
      artifacts[path] = await readFile(join(root, path), 'utf8').catch((error) => {
        if (error.code === 'ENOENT') return null;
        throw error;
      });
    }
  }
  return { journal, artifacts };
}

test('partial publication failures and crashes recover the entire previous set', async (t) => {
  for (const crash of [false, true]) {
    const positions = crash ? [1, PUBLICATION_CHANGE_COUNT - 1] : [1, 2, PUBLICATION_CHANGE_COUNT];
    for (const position of positions) {
      await t.test(`${crash ? 'crash' : 'error'} after replacement ${position}`, async () => {
        const root = await initializePublicationRoot();
        try {
          const before = await officialState(root);
          let replacements = 0;
          await assert.rejects(
            () => generateAgentCatalog({
              repoRoot: root,
              ...generationFetchers(registryFixture('0.74.0')),
              hooks: {
                afterReplace: () => {
                  if (++replacements === position) {
                    throw crash ? new SimulatedPublicationCrash() : new Error('replace failed');
                  }
                },
              },
            }),
            crash ? SimulatedPublicationCrash : /replace failed/,
          );
          if (crash) {
            assert.notEqual((await officialState(root)).snapshot, before.snapshot);
            assert.equal(await recoverAgentCatalogPublication(root), true);
          }
          assert.deepEqual(await officialState(root), before);
          assert.equal(await recoverAgentCatalogPublication(root), false, 'recovery is idempotent');
          for (const path of ['resources', 'web/public/agent-icons']) {
            assert.equal((await readdir(join(root, path))).some((name) => name.includes('.catalog-')), false);
          }
        } finally {
          await rm(root, { recursive: true, force: true });
        }
      });
    }
  }
});

test('a fully replaced publication confirms the complete new set without requiring backups', async () => {
  const root = await initializePublicationRoot();
  try {
    const before = await officialState(root);
    let replacements = 0;
    await assert.rejects(() => generateAgentCatalog({
      repoRoot: root,
      ...generationFetchers(registryFixture('0.74.0')),
      hooks: {
        afterReplace: () => {
          if (++replacements === PUBLICATION_CHANGE_COUNT) throw new SimulatedPublicationCrash();
        },
      },
    }), SimulatedPublicationCrash);
    const afterCrash = await officialState(root);
    assert.notEqual(afterCrash.snapshot, before.snapshot);
    assert.notEqual(afterCrash.catalog, before.catalog);
    assert.equal(JSON.parse(afterCrash.snapshot).version, '0.74.0');
    assert.equal(afterCrash.icons.some(([name]) => name === 'claude-legacy.svg'), false);
    for (const [name, content] of afterCrash.icons) {
      assert.equal(content, before.icons.find(([previousName]) => previousName === name)[1], name);
    }
    const journal = JSON.parse(await readFile(join(root, PUBLICATION_JOURNAL), 'utf8'));
    for (const record of journal.records) {
      if (record.backup) await rm(join(root, record.backup), { force: true });
    }
    assert.equal(await recoverAgentCatalogPublication(root), true);
    assert.deepEqual(await officialState(root), afterCrash);
    assert.equal(await recoverAgentCatalogPublication(root), false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('interrupted first publication restores absent metadata files', async () => {
  const root = await createGenerationRoot();
  try {
    const before = await officialState(root);
    let replacements = 0;
    await assert.rejects(() => generateAgentCatalog({
      repoRoot: root,
      ...generationFetchers(),
      hooks: {
        afterReplace: () => {
          if (++replacements === 1) throw new SimulatedPublicationCrash();
        },
      },
    }), SimulatedPublicationCrash);
    await recoverAgentCatalogPublication(root);
    assert.deepEqual(await officialState(root), before);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('a missing removal record blocks both publication confirmation and rollback', async (t) => {
  for (const mode of ['confirm', 'rollback']) {
    await t.test(mode, async (t) => {
      const root = await initializePublicationRoot();
      t.after(() => rm(root, { recursive: true, force: true }));
      const before = await officialState(root);
      const catalog = 'resources/agent-catalog.json';
      await assert.rejects(generateAgentCatalog({
        repoRoot: root,
        ...generationFetchers(registryFixture('0.74.0')),
        hooks: {
          afterReplace: ({ target, operation }) => {
            if (mode === 'confirm' ? target === catalog : operation === 'remove') {
              throw new SimulatedPublicationCrash();
            }
          },
        },
      }), SimulatedPublicationCrash);
      const journalPath = join(root, PUBLICATION_JOURNAL);
      const intact = await readFile(journalPath, 'utf8');
      const journal = JSON.parse(intact);
      const records = journal.records;
      journal.records = records.filter(record => record.operation !== 'remove');
      assert.equal(records.length - journal.records.length, 1);
      await writeFile(journalPath, JSON.stringify(journal));
      if (mode === 'rollback') await rm(join(root, catalog));

      const outputs = await officialState(root);
      const evidence = await publicationEvidence(root, records);
      for (const recover of [
        () => recoverAgentCatalogPublication(root),
        () => generateAgentCatalog({ repoRoot: root, offline: true }),
      ]) {
        await assert.rejects(recover, /recovery journal/i);
        assert.deepEqual(await officialState(root), outputs);
        assert.deepEqual(await publicationEvidence(root, records), evidence);
      }
      await writeFile(journalPath, intact);
      assert.equal(await recoverAgentCatalogPublication(root), true);
      assert.deepEqual(await officialState(root), before);
      assert.equal(await recoverAgentCatalogPublication(root), false);
    });
  }
});

test('recovery rejects substituted targets, altered phases and unverified legacy journals', async (t) => {
  const root = await initializePublicationRoot();
  t.after(() => rm(root, { recursive: true, force: true }));
  await assert.rejects(generateAgentCatalog({
    repoRoot: root,
    ...generationFetchers(registryFixture('0.74.0')),
    hooks: {
      afterReplace: ({ operation }) => {
        if (operation === 'remove') throw new SimulatedPublicationCrash();
      },
    },
  }), SimulatedPublicationCrash);
  const journalPath = join(root, PUBLICATION_JOURNAL);
  const intact = await readFile(journalPath, 'utf8');
  const { records } = JSON.parse(intact);
  const outputs = await officialState(root);
  for (const invalid of [
    intact.replaceAll('claude-legacy.svg', 'other-legacy.svg'),
    intact.replace('publishing', 'rolling-back'),
    JSON.stringify({ schemaVersion: 2, phase: 'publishing', records }),
  ]) {
    assert.notEqual(invalid, intact);
    await writeFile(journalPath, invalid);
    const evidence = await publicationEvidence(root, records);
    await assert.rejects(recoverAgentCatalogPublication(root), /recovery journal/i);
    assert.deepEqual(await officialState(root), outputs);
    assert.deepEqual(await publicationEvidence(root, records), evidence);
  }
  await writeFile(journalPath, intact);
  assert.equal(await recoverAgentCatalogPublication(root), true);
  assert.deepEqual(await officialState(root), outputs);
});

test('invalid recovery sources preserve the journal, backups and official files', async (t) => {
  for (const scenario of ['corrupt-backup', 'missing-backup', 'invalid-record', 'incomplete-journal']) {
    await t.test(scenario, async () => {
      const root = await initializePublicationRoot();
      try {
        let replacements = 0;
        await assert.rejects(() => generateAgentCatalog({
          repoRoot: root,
          ...generationFetchers(registryFixture('0.74.0')),
          hooks: {
            afterReplace: () => {
              if (++replacements === PUBLICATION_CHANGE_COUNT - 1) throw new SimulatedPublicationCrash();
            },
          },
        }), SimulatedPublicationCrash);
        const journalPath = join(root, PUBLICATION_JOURNAL);
        const journal = JSON.parse(await readFile(journalPath, 'utf8'));
        if (scenario === 'corrupt-backup') {
          await writeFile(join(root, journal.records[1].backup), 'corrupt backup');
        } else if (scenario === 'missing-backup') {
          await rm(join(root, journal.records[1].backup));
        } else if (scenario === 'incomplete-journal') {
          journal.records = journal.records.filter(record => !record.target.endsWith('.svg'));
          await writeFile(journalPath, JSON.stringify(journal));
        } else {
          journal.records.at(-1).operation = 'invalid';
          await writeFile(journalPath, JSON.stringify(journal));
        }
        const outputs = await officialState(root);
        const evidence = await publicationEvidence(root);
        await assert.rejects(() => recoverAgentCatalogPublication(root), /backup|recovery/i);
        assert.deepEqual(await officialState(root), outputs);
        assert.deepEqual(await publicationEvidence(root), evidence);
      } finally {
        await rm(root, { recursive: true, force: true });
      }
    });
  }
});

test('missing validation evidence aborts generation before artwork validation or publication', async (t) => {
  for (const scenario of ['missing-official-version', 'missing-local-version', 'invalid-local-version']) {
    await t.test(scenario, async () => {
      const root = await initializeGenerationRoot();
      try {
        const before = await officialState(root);
        const policy = officialPolicy();
        const registry = registryFixture('0.74.0');
        if (scenario === 'missing-official-version') {
          delete policy.validatedVersions.qoder;
        } else {
          const local = JSON.parse(await readFile(new URL('../resources/acp-registry-local.json', import.meta.url), 'utf8'));
          for (const agent of local.agents) {
            delete policy.validatedVersions[agent.id];
            registry.agents = registry.agents.filter((entry) => entry.id !== agent.id);
          }
          if (scenario === 'missing-local-version') {
            delete local.agents[0].provenance.validatedVersion;
          } else {
            local.agents[0].version = 'latest';
            local.agents[0].provenance.validatedVersion = 'latest';
          }
          await writeFile(join(root, 'resources', 'acp-registry-local.json'), JSON.stringify(local));
        }
        await writeFile(join(root, 'configs', 'agent-catalog-policy.json'), JSON.stringify(policy));
        let validatedIcons = 0;
        await assert.rejects(() => generateAgentCatalog({
          repoRoot: root,
          ...generationFetchers(registry),
          hooks: { beforeIconValidation: () => { validatedIcons += 1; } },
        }), /validated version/i);
        assert.equal(validatedIcons, 0);
        assert.deepEqual(await officialState(root), before);
        assert.equal(await recoverAgentCatalogPublication(root), false);
      } finally {
        await rm(root, { recursive: true, force: true });
      }
    });
  }
});
