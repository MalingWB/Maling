import { createHash } from 'node:crypto';
import {
  access, copyFile, mkdir, mkdtemp, readFile, readdir, rename, rm, writeFile,
} from 'node:fs/promises';
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { tmpdir } from 'node:os';
import { setTimeout as delay } from 'node:timers/promises';
import { isDeepStrictEqual } from 'node:util';
import lock from 'proper-lockfile';
import npa from 'npm-package-arg';
import semver from 'semver';

export const ACP_REGISTRY_URL = 'https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json';
export const LOCAL_SUPPLEMENT_RESOURCE_PATH = 'resources/acp-registry-local.json';
export const BUILTIN_AGENT_IDS = [
  'claude-acp',
  'codebuddy-code',
  'codex-acp',
  'pi-acp',
  'deepseek-harness',
  'zcode-acp',
  'qoder',
  'kimi',
  'cursor',
  'gemini',
  'goose',
  'qwen-code',
  'opencode',
  'amp-acp',
];

const repoRoot = dirname(dirname(fileURLToPath(import.meta.url)));
const operatingSystems = ['windows', 'macos', 'linux'];
const architectures = ['x86_64', 'aarch64'];
const sourceKinds = ['official-registry', 'local-supplement'];
const integrationOrigins = ['official', 'community-adapter'];
const publicationJournalSchemaVersion = 3;
const policyTarget = 'configs/agent-catalog-policy.json';
const snapshotTarget = 'resources/acp-registry.snapshot.json';
const catalogTarget = 'resources/agent-catalog.json';
const iconPrefix = 'web/public/agent-icons/';
const generationLockTarget = 'resources/.agent-catalog-generation';
const GENERATION_LOCK_STALE_MS = 30_000;
const GENERATION_LOCK_UPDATE_MS = 1_000;
// Allow a recently orphaned lock to become stale before giving up.
const GENERATION_LOCK_TIMEOUT_MS = GENERATION_LOCK_STALE_MS + 5_000;
const GENERATION_LOCK_RETRY_MS = 50;
const GENERATION_LOCK_MAX_RETRY_MS = 1_000;
const NETWORK_TIMEOUT_MS = 15_000;
const NETWORK_MAX_ATTEMPTS = 3;
const NETWORK_RETRY_BASE_DELAY_MS = 500;

const overrides = {
  'claude-acp': {
    label: 'Claude', iconKey: 'claude', primaryAgentDir: '.claude', compatibleAgentDirs: [],
    localCommand: 'claude-agent-acp', installedCommand: 'claude',
    supportsSystemPrompt: true,
  },
  'codex-acp': {
    label: 'Codex', iconKey: 'codex', primaryAgentDir: '.codex', compatibleAgentDirs: ['.agents'],
    localCommand: 'codex-acp', installedCommand: 'codex',
  },
  cursor: {
    label: 'Cursor', iconKey: 'cursor', command: 'cursor-agent', args: ['acp'],
    primaryAgentDir: '.cursor', compatibleAgentDirs: ['.agents'],
  },
  gemini: {
    label: 'Gemini', iconKey: 'gemini', primaryAgentDir: '.gemini', compatibleAgentDirs: ['.agents'],
    localCommand: 'gemini',
  },
  'codebuddy-code': {
    label: 'CodeBuddy Code', iconKey: 'codebuddy-code', primaryAgentDir: '.codebuddy', compatibleAgentDirs: [],
    localCommand: 'codebuddy',
  },
  goose: {
    label: 'Goose', iconKey: 'goose', command: 'goose', args: ['acp'],
    primaryAgentDir: '.goose', compatibleAgentDirs: [],
  },
  'qwen-code': {
    label: 'Qwen Code', iconKey: 'qwen-code', primaryAgentDir: '.qwen', compatibleAgentDirs: [],
    localCommand: 'qwen',
  },
  opencode: {
    label: 'OpenCode', iconKey: 'opencode', command: 'opencode', args: ['acp'],
    primaryAgentDir: '.opencode', compatibleAgentDirs: ['.agents'],
  },
  kimi: {
    label: 'Kimi Code', iconKey: 'kimi', command: 'kimi', args: ['acp'],
    primaryAgentDir: '.kimi-code', compatibleAgentDirs: ['.agents'],
  },
  'amp-acp': {
    label: 'Amp', iconKey: 'amp-acp', command: 'amp-acp', args: [],
    primaryAgentDir: '.agents', compatibleAgentDirs: ['.claude'],
  },
  'pi-acp': {
    label: 'Pi', iconKey: 'pi-acp', primaryAgentDir: '.pi/agent',
    localCommand: 'pi-acp', installedCommand: 'pi',
    projectPrimaryAgentDir: '.pi', compatibleAgentDirs: ['.agents'],
  },
  qoder: {
    label: 'Qoder', iconKey: 'qoder', primaryAgentDir: '.qoder', compatibleAgentDirs: ['.agents'],
    excludedPlatforms: [{ os: 'windows', arch: 'aarch64' }],
  },
};

export function buildAgentCatalog(
  registry,
  fetchedAt = new Date().toISOString(),
  policy = {},
  localSupplement = { agents: [] },
  localSupplementSha256 = '',
) {
  validatePolicy(policy);
  if (!registry || !Array.isArray(registry.agents)) {
    throw new Error('ACP Registry response does not contain an agents array.');
  }
  if (!localSupplement || !Array.isArray(localSupplement.agents)) {
    throw new Error('Local Agent supplement must contain an agents array.');
  }
  const resolvedLocalDigest = localSupplementSha256
    || (localSupplement.agents.length === 0 && sha256(JSON.stringify(localSupplement)));
  if (!/^[a-f0-9]{64}$/.test(resolvedLocalDigest ?? '')) {
    throw new Error('Local Agent supplement digest is required.');
  }

  const pins = policy.versionPins ?? {};
  const validatedVersions = policy.validatedVersions ?? {};
  const launchOverrides = policy.launchOverrides ?? {};
  const byId = new Map(registry.agents.map((agent) => [agent.id, agent]));
  const localById = new Map(localSupplement.agents.map((agent) => [agent.id, agent]));
  for (const id of localById.keys()) {
    if (byId.has(id)) {
      throw new Error(`Agent ${id} exists in both official Registry and local supplement.`);
    }
  }
  const catalogIds = new Set([...byId.keys(), ...localById.keys()]);
  const missing = BUILTIN_AGENT_IDS.filter((id) => !catalogIds.has(id));
  const extra = [...localById.keys()].filter((id) => !BUILTIN_AGENT_IDS.includes(id));
  if (missing.length > 0) {
    throw new Error(`ACP Registry is missing required agents: ${missing.join(', ')}.`);
  }
  if (extra.length > 0) {
    throw new Error(`Agent catalog contains uncurated agents: ${extra.join(', ')}.`);
  }
  for (const id of BUILTIN_AGENT_IDS) {
    if (localById.has(id)) {
      if (Object.hasOwn(validatedVersions, id)) {
        throw new Error(`Local Agent ${id} must carry its validated version in local provenance, not policy.`);
      }
      continue;
    }
    if (!Object.hasOwn(validatedVersions, id)) {
      throw new Error(`Agent ${id} is missing an explicit validated version.`);
    }
    validateValidatedVersion(id, validatedVersions[id]);
  }

  const agents = BUILTIN_AGENT_IDS.map((id) => {
    const local = localById.get(id);
    if (local) return localCatalogAgent(id, local);
    const agent = byId.get(id);
    const override = { ...overrides[id], ...(launchOverrides[id] ?? {}) };
    const distribution = resolveDistributionDefaults(agent.distribution);
    const pin = pins[id];
    if (pin !== undefined) {
      if (!agent.distribution?.npx || override.command || override.args) {
        throw new Error(`Agent ${id} version pin requires an npx-managed template.`);
      }
      const spec = npa(agent.distribution.npx.package);
      if (!spec.registry || !spec.name || !['version', 'range', 'tag'].includes(spec.type)) {
        throw new Error(`Agent ${id} version pin requires an npm registry package.`);
      }
      distribution.args[1] = `${spec.name}@${pin}`;
    }
    if (override.extraArgs?.length) distribution.args.push(...override.extraArgs);
    const version = pin ?? agent.version;
    const validatedVersion = validatedVersions[id];
    return {
      id,
      label: override.label ?? agent.name,
      version,
      provenance: {
        sourceKind: 'official-registry',
        integrationOrigin: 'official',
        validatedVersion,
      },
      description: String(agent.description ?? ''),
      repository: agent.repository ?? null,
      website: agent.website ?? null,
      iconKey: override.iconKey ?? id,
      iconUrl: agent.icon,
      command: override.command ?? distribution.command,
      args: override.args ?? distribution.args,
      localLaunch: override.localCommand
        ? {
          command: override.localCommand,
          args: [...(agent.distribution?.npx?.args ?? []), ...(override.extraArgs ?? [])],
        }
        : null,
      installedCommand: override.installedCommand ?? null,
      env: distribution.env,
      primaryAgentDir: override.primaryAgentDir ?? null,
      projectPrimaryAgentDir: override.projectPrimaryAgentDir ?? null,
      compatibleAgentDirs: override.compatibleAgentDirs ?? [],
      supportsSystemPrompt: override.supportsSystemPrompt ?? false,
      supportsExternalSessionSync: false,
      excludedPlatforms: validateExcludedPlatforms(id, override.excludedPlatforms),
    };
  });
  for (const agent of agents) validateCatalogVersions(agent);

  return {
    schemaVersion: 2,
    source: {
      officialRegistry: {
        url: ACP_REGISTRY_URL,
        registryVersion: String(registry.version ?? ''),
        fetchedAt,
      },
      localSupplement: {
        path: LOCAL_SUPPLEMENT_RESOURCE_PATH,
        sha256: resolvedLocalDigest,
        fetchedAt,
      },
    },
    agents,
  };
}

function validatePolicy(policy) {
  if (!policy || typeof policy !== 'object' || Array.isArray(policy)
      || Object.keys(policy).some((key) => !['versionPins', 'validatedVersions', 'launchOverrides'].includes(key))) {
    throw new Error('Invalid Agent catalog policy.');
  }
  const pins = policy.versionPins === undefined ? {} : policy.versionPins;
  if (!pins || typeof pins !== 'object' || Array.isArray(pins)) {
    throw new Error('versionPins must be an object.');
  }
  for (const [id, version] of Object.entries(pins)) {
    if (!BUILTIN_AGENT_IDS.includes(id)) throw new Error(`Unknown Agent version pin: ${id}`);
    if (!isExactSemanticVersion(version) || npa.resolve('version-pin', version).type !== 'version') {
      throw new Error(`Agent ${id} version pin must be an exact npm version; versionPins[${id}]=${JSON.stringify(version)}.`);
    }
  }
  const validatedVersions = policy.validatedVersions === undefined ? {} : policy.validatedVersions;
  if (!validatedVersions || typeof validatedVersions !== 'object' || Array.isArray(validatedVersions)) {
    throw new Error('validatedVersions must be an object.');
  }
  for (const [id, version] of Object.entries(validatedVersions)) {
    if (!BUILTIN_AGENT_IDS.includes(id)) throw new Error(`Unknown Agent validated version: ${id}`);
    validateValidatedVersion(id, version);
  }
  const launchOverrides = policy.launchOverrides === undefined ? {} : policy.launchOverrides;
  if (!launchOverrides || typeof launchOverrides !== 'object' || Array.isArray(launchOverrides)) {
    throw new Error('launchOverrides must be an object.');
  }
  for (const [id, override] of Object.entries(launchOverrides)) {
    if (!BUILTIN_AGENT_IDS.includes(id)) throw new Error(`Unknown Agent launch override: ${id}`);
    if (!override || typeof override !== 'object' || Array.isArray(override)) {
      throw new Error(`Agent ${id} launch override must be an object.`);
    }
    const allowed = new Set(['extraArgs', 'localCommand', 'installedCommand']);
    if (Object.keys(override).some((key) => !allowed.has(key))) {
      throw new Error(`Agent ${id} launch override contains an unsupported field.`);
    }
    if (override.extraArgs !== undefined && (
      !Array.isArray(override.extraArgs) || override.extraArgs.some((arg) => typeof arg !== 'string' || !arg)
    )) throw new Error(`Agent ${id} extraArgs must be non-empty strings.`);
    for (const field of ['localCommand', 'installedCommand']) {
      if (override[field] !== undefined && (typeof override[field] !== 'string' || !override[field].trim())) {
        throw new Error(`Agent ${id} ${field} must be a non-empty string.`);
      }
    }
  }
}

function localCatalogAgent(id, agent) {
  if (!agent || typeof agent !== 'object') throw new Error(`Local Agent ${id} must be an object.`);
  const provenance = agent.provenance;
  validateCatalogProvenance(id, provenance);
  if (provenance.sourceKind !== 'local-supplement') {
    throw new Error(`Local Agent ${id} has invalid provenance.`);
  }
  if (agent.version !== provenance.validatedVersion) {
    throw new Error(`Local Agent ${id} version must equal its validated version.`);
  }
  const iconKey = String(agent.iconKey ?? id);
  validateIconKey(id, iconKey);
  return {
    id,
    label: String(agent.label ?? ''),
    version: String(agent.version ?? ''),
    provenance: {
      sourceKind: 'local-supplement',
      integrationOrigin: provenance.integrationOrigin,
      validatedVersion: provenance.validatedVersion,
    },
    description: String(agent.description ?? ''),
    repository: agent.repository ?? null,
    website: agent.website ?? null,
    iconKey,
    iconUrl: String(agent.iconUrl ?? ''),
    command: String(agent.command ?? ''),
    args: Array.isArray(agent.args) ? agent.args.map(String) : [],
    localLaunch: agent.localLaunch ?? null,
    installedCommand: agent.installedCommand ?? null,
    env: agent.env ?? {},
    primaryAgentDir: agent.primaryAgentDir ?? null,
    projectPrimaryAgentDir: agent.projectPrimaryAgentDir ?? null,
    compatibleAgentDirs: Array.isArray(agent.compatibleAgentDirs) ? agent.compatibleAgentDirs : [],
    supportsSystemPrompt: agent.supportsSystemPrompt ?? false,
    supportsExternalSessionSync: false,
    excludedPlatforms: validateExcludedPlatforms(id, agent.excludedPlatforms),
  };
}

function isExactSemanticVersion(version) {
  const parsed = typeof version === 'string' ? semver.parse(version) : null;
  return parsed !== null && `${parsed.version}${parsed.build.length ? `+${parsed.build.join('.')}` : ''}` === version;
}

function isExactCalendarDate(version) {
  if (typeof version !== 'string' || !/^\d{4}\.\d{2}\.\d{2}$/.test(version) || version.startsWith('0000')) return false;
  const iso = version.replaceAll('.', '-');
  const date = new Date(`${iso}T00:00:00Z`);
  // Date normalizes e.g. November 31 to December 1; require an exact round trip.
  return !Number.isNaN(date.getTime()) && date.toISOString().slice(0, 10) === iso;
}

function validateCatalogVersions({ id, version, provenance }) {
  validateCatalogProvenance(id, provenance);
  const official = provenance.sourceKind === 'official-registry';
  const valid = official && id === 'cursor'
    ? isExactCalendarDate(version)
    : isExactSemanticVersion(version) || (official && typeof version === 'string' && /^\d+\.\d+\.\d+$/.test(version));
  if (!valid) {
    throw new Error(`Agent ${id} has an invalid candidate version: ${JSON.stringify(version)}.`);
  }
}

function validateValidatedVersion(id, version) {
  if (!isExactSemanticVersion(version)) {
    throw new Error(`Agent ${id} validated version must be an exact semantic version; validatedVersion=${JSON.stringify(version)}.`);
  }
}

function validateCatalogProvenance(id, provenance) {
  if (!provenance || !sourceKinds.includes(provenance.sourceKind)
      || !integrationOrigins.includes(provenance.integrationOrigin)) {
    throw new Error(`Agent ${id} has invalid provenance.`);
  }
  validateValidatedVersion(id, provenance.validatedVersion);
}

function validateExcludedPlatforms(id, value = []) {
  if (!Array.isArray(value)) throw new Error(`Agent ${id} excludedPlatforms must be an array.`);
  const seen = new Set();
  return value.map((platform) => {
    if (!platform || !operatingSystems.includes(platform.os) || !architectures.includes(platform.arch)) {
      throw new Error(`Agent ${id} has an invalid platform selector.`);
    }
    const key = `${platform.os}/${platform.arch}`;
    if (seen.has(key)) throw new Error(`Agent ${id} has duplicate platform selector ${key}.`);
    seen.add(key);
    return { os: platform.os, arch: platform.arch };
  });
}

function validateIconKey(id, iconKey) {
  if (!iconKey || iconKey === '.' || iconKey === '..' || iconKey.includes('/') || iconKey.includes('\\')) {
    throw new Error(`Agent ${id} has an invalid icon key.`);
  }
}

function resolveDistributionDefaults(distribution = {}) {
  if (distribution.npx) {
    return {
      command: 'npx',
      args: ['-y', distribution.npx.package, ...(distribution.npx.args ?? [])],
      env: distribution.npx.env ?? {},
    };
  }
  if (distribution.uvx) {
    return {
      command: 'uvx',
      args: [distribution.uvx.package, ...(distribution.uvx.args ?? [])],
      env: distribution.uvx.env ?? {},
    };
  }
  return { command: '', args: [], env: {} };
}

export class SimulatedPublicationCrash extends Error {
  constructor(message = 'Simulated Agent catalog publication crash.') {
    super(message);
    this.name = 'SimulatedPublicationCrash';
  }
}

class CatalogHttpError extends Error {
  constructor(url, status) {
    super(`HTTP ${status} from ${url}`);
    this.name = 'CatalogHttpError';
    this.code = 'AGENT_CATALOG_HTTP_ERROR';
    this.status = status;
    this.retryable = status === 408 || status === 425 || status === 429 || status >= 500;
  }
}

export class AgentCatalogFetchError extends Error {
  constructor({ stage, url, attempts, cause }) {
    super(
      `Agent catalog ${stage} request failed after ${attempts} attempts for ${url}: ${describeError(cause)}`,
      { cause },
    );
    this.name = 'AgentCatalogFetchError';
    this.code = 'AGENT_CATALOG_FETCH_FAILED';
    this.stage = stage;
    this.url = url;
    this.attempts = attempts;
  }
}

class AgentCatalogIconError extends Error {
  constructor({ agentId, iconPath, cause }) {
    super(
      `Agent ${agentId} icon unavailable at ${iconPath}: ${describeError(cause)}`,
      { cause },
    );
    this.name = 'AgentCatalogIconError';
    this.code = 'AGENT_CATALOG_ICON_UNAVAILABLE';
    this.agentId = agentId;
    this.iconPath = iconPath;
  }
}

async function fetchJson(url, { signal } = {}) {
  const response = await fetch(url, { headers: { accept: 'application/json' }, signal });
  if (!response.ok) throw new CatalogHttpError(url, response.status);
  return response.json();
}

async function requestWithRetry(url, stage, request, options = {}) {
  const maxAttempts = options.maxAttempts ?? NETWORK_MAX_ATTEMPTS;
  const timeoutMs = options.timeoutMs ?? NETWORK_TIMEOUT_MS;
  const retrySleep = options.retrySleep ?? delay;
  let lastError;

  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    try {
      return await request({ signal: AbortSignal.timeout(timeoutMs), attempt });
    } catch (error) {
      lastError = error;
      if (attempt === maxAttempts || !isRetryableRequestError(error)) break;
      await retrySleep(NETWORK_RETRY_BASE_DELAY_MS * 2 ** (attempt - 1));
    }
  }

  throw new AgentCatalogFetchError({ stage, url, attempts: maxAttempts, cause: lastError });
}

function isRetryableRequestError(error) {
  return !(error instanceof CatalogHttpError) || error.retryable;
}

function describeError(error) {
  if (!error) return 'unknown error';
  const message = error instanceof Error ? error.message : String(error);
  const code = error?.cause?.code ?? error?.code;
  return code && !message.includes(code) ? `${message} (${code})` : message;
}

export async function generateAgentCatalog(options = {}) {
  const root = resolve(options.repoRoot ?? repoRoot);
  const paths = catalogPaths(root);
  const locked = (work) => withRecoveredCatalog(root, options.lockTimeoutMs, work);
  const readInputs = () => readGenerationInputs(paths, options.offline);
  if (options.offline) {
    return locked(async () => {
      const prepared = await prepareCatalog(options, await readInputs());
      return stageAndPublishCatalog(root, prepared, options.hooks);
    });
  }

  // Fetch without holding the lock. Recover again on re-entry in case another
  // publisher was interrupted while we were fetching.
  const inputs = await locked(readInputs);
  const prepared = await prepareCatalog(options, inputs);
  return locked(() => stageAndPublishCatalog(root, prepared, options.hooks));
}

async function readGenerationInputs(paths, offline) {
  const [policy, localSupplement, snapshot, catalog] = await Promise.all([
    readFile(paths.policy, 'utf8'),
    readFile(paths.localSupplement, 'utf8'),
    offline ? readFile(paths.snapshot, 'utf8') : readOptionalFile(paths.snapshot),
    readOptionalFile(paths.catalog),
  ]);
  const previousCatalog = catalog === null ? null : JSON.parse(catalog);
  if (catalog !== null && !Array.isArray(previousCatalog?.agents)) {
    throw new Error('Existing Agent catalog does not contain an agents array.');
  }
  return {
    policy: JSON.parse(policy),
    localSupplement: JSON.parse(localSupplement),
    previousCatalog,
    snapshot: offline ? JSON.parse(snapshot) : null,
    inputDigests: new Map([
      [policyTarget, sha256(policy)],
      [LOCAL_SUPPLEMENT_RESOURCE_PATH, sha256(localSupplement)],
      [snapshotTarget, snapshot === null ? null : sha256(snapshot)],
      [catalogTarget, catalog === null ? null : sha256(catalog)],
    ]),
  };
}

async function prepareCatalog(options, inputs) {
  const offline = options.offline ?? false;
  const hooks = options.hooks ?? {};
  const { policy, localSupplement, previousCatalog, inputDigests } = inputs;
  const localDigest = inputDigests.get(LOCAL_SUPPLEMENT_RESOURCE_PATH);
  const networkOptions = {
    maxAttempts: options.networkMaxAttempts,
    timeoutMs: options.networkTimeoutMs,
    retrySleep: options.retrySleep,
  };
  const fetchJsonImpl = options.fetchJson ?? fetchJson;

  await hooks.beforeRegistryFetch?.();
  const registry = offline
    ? inputs.snapshot
    : await requestWithRetry(
      ACP_REGISTRY_URL,
      'registry',
      ({ signal }) => fetchJsonImpl(ACP_REGISTRY_URL, { signal }),
      networkOptions,
    );
  await hooks.afterRegistryFetch?.();
  const raw = `${JSON.stringify(registry, null, 2)}\n`;
  const sourceDateEpoch = process.env.SOURCE_DATE_EPOCH;
  const fetchedAt = sourceDateEpoch
    ? new Date(Number(sourceDateEpoch) * 1000).toISOString()
    : new Date().toISOString();
  const previousFetchedAt = previousCatalog?.source?.officialRegistry?.fetchedAt;
  const snapshotFetchedAt = !sourceDateEpoch
    && typeof previousFetchedAt === 'string'
    && Number.isFinite(Date.parse(previousFetchedAt))
    ? previousFetchedAt
    : fetchedAt;
  const catalog = buildAgentCatalog(registry, snapshotFetchedAt, policy, localSupplement, localDigest);
  if (snapshotFetchedAt !== fetchedAt && !isDeepStrictEqual(catalog, previousCatalog)) {
    catalog.source.officialRegistry.fetchedAt = fetchedAt;
    catalog.source.localSupplement.fetchedAt = fetchedAt;
  }

  if (!offline) {
    for (const agent of catalog.agents) {
      if (!Object.hasOwn(policy.versionPins ?? {}, agent.id)) continue;
      const spec = npa(agent.args[1]);
      const url = `https://registry.npmjs.org/${encodeURIComponent(spec.name)}/${encodeURIComponent(spec.fetchSpec)}`;
      await hooks.beforeNpmPinValidation?.();
      const metadata = await requestWithRetry(
        url,
        `npm metadata for ${agent.id}`,
        ({ signal }) => fetchJsonImpl(url, { signal }),
        networkOptions,
      );
      if (!metadata || metadata.version !== spec.fetchSpec) {
        throw new Error(`Pinned package ${agent.args[1]} validation failed.`);
      }
    }
  }

  return { raw, catalog, previousCatalog, inputDigests };
}

async function stageAndPublishCatalog(root, prepared, hooks = {}) {
  const { raw, catalog } = prepared;
  const staging = await mkdtemp(join(tmpdir(), 'gold-band-agent-catalog-'));
  try {
    await writeFile(join(staging, 'snapshot.json'), raw, 'utf8');
    await writeFile(join(staging, 'agent-catalog.json'), `${JSON.stringify(catalog, null, 2)}\n`, 'utf8');
    await stageIcons(root, staging, catalog, hooks);
    await hooks.beforeCatalogValidation?.();
    const staged = await validateStagedCatalog(staging, catalog);
    await publishStagedCatalog(root, staged, prepared, hooks);
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
  return catalog;
}

function catalogPaths(root) {
  return {
    snapshot: join(root, snapshotTarget),
    catalog: join(root, catalogTarget),
    policy: join(root, policyTarget),
    localSupplement: join(root, LOCAL_SUPPLEMENT_RESOURCE_PATH),
    icons: join(root, iconPrefix),
    journal: join(root, 'resources', '.agent-catalog-publish-journal.json'),
    generationLock: join(root, generationLockTarget),
  };
}

async function lockAgentCatalogGeneration(target, timeoutMs = GENERATION_LOCK_TIMEOUT_MS) {
  if (!Number.isFinite(timeoutMs) || timeoutMs < 0) {
    throw new RangeError('lockTimeoutMs must be a finite non-negative number.');
  }
  const deadline = performance.now() + timeoutMs;
  let retryMs = GENERATION_LOCK_RETRY_MS;
  for (;;) {
    try {
      // proper-lockfile's built-in retries include permanent filesystem failures.
      return await lock(target, {
        realpath: false, stale: GENERATION_LOCK_STALE_MS, update: GENERATION_LOCK_UPDATE_MS,
        retries: 0,
      });
    } catch (cause) {
      if (cause.code !== 'ELOCKED') throw cause;
      const remaining = deadline - performance.now();
      if (remaining > 0) await delay(Math.min(retryMs, remaining));
      if (performance.now() >= deadline) {
        throw Object.assign(new Error(`Agent catalog lock timed out after ${timeoutMs} ms: ${target}`, { cause }), {
          code: 'AGENT_CATALOG_LOCK_TIMEOUT', timeoutMs, path: target,
        });
      }
      retryMs = Math.min(retryMs * 2, GENERATION_LOCK_MAX_RETRY_MS);
    }
  }
}

async function withRecoveredCatalog(root, timeoutMs, work) {
  const release = await lockAgentCatalogGeneration(catalogPaths(root).generationLock, timeoutMs);
  try {
    const recovered = await recoverAgentCatalogPublicationUnlocked(root);
    return work ? await work() : recovered;
  } finally {
    await release();
  }
}

function relativeTarget(root, target) {
  const value = relative(root, target);
  if (!value || value.startsWith('..') || isAbsolute(value)) {
    throw new Error(`Agent catalog target escapes repository: ${target}`);
  }
  return value.split(sep).join('/');
}

async function stageIcons(root, staging, catalog, hooks) {
  const sourceDir = join(root, iconPrefix);
  const targetDir = join(staging, 'icons');
  await mkdir(targetDir, { recursive: true });
  const iconKeys = new Set();
  for (const agent of catalog.agents) {
    if (iconKeys.has(agent.iconKey)) throw new Error(`Duplicate Agent icon key: ${agent.iconKey}`);
    iconKeys.add(agent.iconKey);
    if (!agent.iconUrl?.startsWith('https://')) {
      throw new Error(`Agent ${agent.id} does not provide an HTTPS icon URL.`);
    }
    const iconPath = join(sourceDir, `${agent.iconKey}.svg`);
    try {
      const svg = await readFile(iconPath, 'utf8');
      await hooks.beforeIconValidation?.();
      const document = svg.trim().replace(/^<\?xml[^?]*\?>\s*/, '');
      if (!/^<svg(?:\s|>)[\s\S]*<\/svg>$/.test(document)) {
        throw new Error('Expected a standalone SVG document.');
      }
      await writeFile(join(targetDir, `${agent.iconKey}.svg`), svg, 'utf8');
    } catch (cause) {
      throw new AgentCatalogIconError({ agentId: agent.id, iconPath, cause });
    }
  }
}

function sha256(content) {
  return createHash('sha256').update(content).digest('hex');
}

async function fileDigest(path) {
  return sha256(await readFile(path));
}

async function readOptionalFile(path) {
  try {
    return await readFile(path, 'utf8');
  } catch (error) {
    if (error.code === 'ENOENT') return null;
    throw error;
  }
}

async function validateStagedCatalog(staging, catalog) {
  if (catalog.schemaVersion !== 2) throw new Error('Agent catalog schema version must be 2.');
  if (catalog.agents.length !== BUILTIN_AGENT_IDS.length) {
    throw new Error('Agent catalog has an unexpected size.');
  }
  if (!catalog.source?.officialRegistry?.url || !catalog.source?.localSupplement?.sha256) {
    throw new Error('Agent catalog source is incomplete.');
  }
  const targets = new Map([
    [snapshotTarget, join(staging, 'snapshot.json')],
    [catalogTarget, join(staging, 'agent-catalog.json')],
  ]);
  const iconKeys = new Set();
  for (const agent of catalog.agents) {
    if (!BUILTIN_AGENT_IDS.includes(agent.id)) throw new Error(`Uncurated Agent in catalog: ${agent.id}`);
    validateCatalogVersions(agent);
    if (iconKeys.has(agent.iconKey)) throw new Error(`Duplicate Agent icon key: ${agent.iconKey}`);
    iconKeys.add(agent.iconKey);
    targets.set(`${iconPrefix}${agent.iconKey}.svg`, join(staging, 'icons', `${agent.iconKey}.svg`));
  }
  const digests = new Map();
  for (const [relativePath, stagedPath] of targets) {
    digests.set(relativePath, await fileDigest(stagedPath));
  }
  const catalogText = await readFile(targets.get(catalogTarget), 'utf8');
  const actualCatalog = JSON.parse(catalogText);
  if (sha256(catalogText) !== digests.get(catalogTarget)
      || JSON.stringify(actualCatalog) !== JSON.stringify(catalog)) {
    throw new Error('Staged Agent catalog does not match the built catalog.');
  }
  return { targets, digests };
}

async function publishStagedCatalog(root, staged, { previousCatalog, inputDigests }, hooks) {
  const paths = catalogPaths(root);
  const generated = staged.targets;
  await mkdir(paths.icons, { recursive: true });
  const previousManagedIcons = new Set(
    previousCatalog?.agents.map((agent) => `${iconPrefix}${agent.iconKey}.svg`),
  );
  const existingIcons = (await readdir(paths.icons, { withFileTypes: true }))
    .filter((entry) => entry.isFile() && entry.name.endsWith('.svg'))
    .map((entry) => `${iconPrefix}${entry.name}`);
  const staleIcons = existingIcons.filter(
    (relativePath) => previousManagedIcons.has(relativePath) && !generated.has(relativePath),
  );
  const records = [];
  const token = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
  let journalReady = false;
  try {
    // Check the files used to prepare this generation against the same originals
    // we will back up. A competing refresh may have committed while we fetched.
    for (const relativePath of [policyTarget, LOCAL_SUPPLEMENT_RESOURCE_PATH, ...generated.keys(), ...staleIcons]) {
      const target = resolve(root, relativePath);
      const original = await readPublicationState(root, relativePath);
      if (inputDigests.has(relativePath) && original.digest !== inputDigests.get(relativePath)) {
        throw Object.assign(new Error(`Agent catalog input changed during refresh: ${target}`), {
          code: 'AGENT_CATALOG_INPUT_CHANGED', path: target,
        });
      }
      if (relativePath === policyTarget || relativePath === LOCAL_SUPPLEMENT_RESOURCE_PATH) continue;
      const newExists = generated.has(relativePath);
      const newDigest = newExists ? staged.digests.get(relativePath) : null;
      // Icons are also the checked-in sources. A staged copy cannot replace a later edit.
      if (newExists && relativePath.startsWith(iconPrefix) && original.digest !== newDigest) {
        throw new Error(`Agent catalog icon changed during staging: ${relativePath}`);
      }
      const originalExists = original.exists;
      const backup = originalExists ? `${target}.catalog-backup-${token}` : null;
      const temp = `${target}.catalog-temp-${token}`;
      const record = {
        target: relativeTarget(root, target),
        operation: newExists ? 'publish' : 'remove',
        temp: relativeTarget(root, temp),
        backup: backup && relativeTarget(root, backup),
        originalExists,
        newExists,
        originalDigest: original.digest,
        newDigest,
      };
      records.push(record);
    }
    // Only replace changed outputs, but a commit and its rollback cover the entire set.
    const changes = records.filter(record => record.originalDigest !== record.newDigest);
    if (changes.length === 0) return;
    validatePublicationRecords(root, records);
    for (const record of records) {
      if (!record.backup) continue;
      const backup = resolve(root, record.backup);
      await copyFile(resolve(root, record.target), backup);
      if (await fileDigest(backup) !== record.originalDigest) {
        throw new Error(`Agent catalog target changed during backup: ${record.target}`);
      }
    }
    for (const record of changes) {
      if (record.newExists) await copyFile(generated.get(record.target), resolve(root, record.temp));
    }
    await writePublicationJournal(paths.journal, 'publishing', records);
    journalReady = true;
    for (const record of changes) {
      await hooks.beforeReplace?.(record);
      await verifyPublicationState(root, [record], 'original');
      const target = resolve(root, record.target);
      if (record.operation === 'publish') {
        await rename(resolve(root, record.temp), target);
      } else {
        await rm(target, { force: true });
      }
      await hooks.afterReplace?.(record);
    }
    await verifyPublicationState(root, records, 'new');
  } catch (error) {
    if (error instanceof SimulatedPublicationCrash) throw error;
    if (journalReady) {
      // An ordinary pre-commit failure must roll back even after the last replacement.
      await writePublicationJournal(paths.journal, 'rolling-back', records);
      await recoverAgentCatalogPublicationUnlocked(root);
    } else {
      await cleanupRecords(root, records);
    }
    throw error;
  }
  // Cleanup is after the commit point; a crash here can confirm the full new set.
  await cleanupRecords(root, records);
  await rm(paths.journal, { force: true });
}

async function cleanupRecords(root, records) {
  for (const record of records) {
    if (record.temp) await rm(resolve(root, record.temp), { force: true });
    if (record.backup) await rm(resolve(root, record.backup), { force: true });
  }
}

async function fileExists(path) {
  try {
    await access(path);
    return true;
  } catch (error) {
    if (error?.code === 'ENOENT') return false;
    throw error;
  }
}

async function writeAtomicFile(target, content) {
  const temp = `${target}.tmp-${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`;
  await mkdir(dirname(target), { recursive: true });
  try {
    await writeFile(temp, content, 'utf8');
    await rename(temp, target);
  } catch (error) {
    await rm(temp, { force: true });
    throw error;
  }
}

export async function recoverAgentCatalogPublication(root, { lockTimeoutMs } = {}) {
  return withRecoveredCatalog(root, lockTimeoutMs);
}

async function recoverAgentCatalogPublicationUnlocked(root) {
  const paths = catalogPaths(root);
  if (!await fileExists(paths.journal)) return false;
  const journal = JSON.parse(await readFile(paths.journal, 'utf8'));
  // The number of retired icons varies by publication. Verify the complete
  // transaction before trusting any paths, even if backups were already cleaned.
  if (journal?.schemaVersion !== publicationJournalSchemaVersion
      || !['publishing', 'rolling-back'].includes(journal.phase)
      || !Array.isArray(journal.records) || journal.digest !== publicationJournalDigest(journal)) {
    throw new Error('Invalid or incomplete Agent catalog recovery journal.');
  }
  validatePublicationRecords(root, journal.records);
  const states = await Promise.all(journal.records.map((record) => readPublicationState(root, record.target)));
  const completeNewSet = states.every((state, index) => matchesPublicationState(state, journal.records[index], 'new'));
  if (journal.phase !== 'publishing' || !completeNewSet) {
    // Validate every required rollback source before changing any official file.
    const restore = journal.records.filter((record, index) => {
      const current = states[index];
      if (matchesPublicationState(current, record, 'original')) return false;
      // A missing file is restorable. Bytes outside both versions belong to another writer.
      if (current.exists && !matchesPublicationState(current, record, 'new')) {
        throw new Error(`Agent catalog recovery conflict: ${record.target}`);
      }
      return true;
    });
    for (const record of restore) {
      if (!record.originalExists) continue;
      const backup = resolve(root, record.backup);
      if (!await fileExists(backup) || await fileDigest(backup) !== record.originalDigest) {
        throw new Error(`Agent catalog backup digest mismatch or missing: ${record.target}`);
      }
    }
    if (journal.phase !== 'rolling-back') {
      await writePublicationJournal(paths.journal, 'rolling-back', journal.records);
    }
    for (const record of restore) {
      const target = resolve(root, record.target);
      if (record.originalExists) {
        // Keep the backup until the whole old set is verified, so recovery can restart.
        const temp = resolve(root, record.temp);
        await copyFile(resolve(root, record.backup), temp);
        await rename(temp, target);
      } else {
        await rm(target, { force: true });
      }
    }
    await verifyPublicationState(root, journal.records, 'original');
  }
  await cleanupRecords(root, journal.records);
  await rm(paths.journal, { force: true });
  return true;
}

function validatePublicationRecords(root, records) {
  const seen = new Set();
  let publishedIcons = 0;
  const validPath = (path) => typeof path === 'string' && path
    && !isAbsolute(path) && relativeTarget(root, resolve(root, path)) === path;
  const validDigest = (digest) => typeof digest === 'string' && /^[a-f0-9]{64}$/.test(digest);
  for (const record of records) {
    if (!record || !validPath(record.target) || seen.has(record.target)
        || !['publish', 'remove'].includes(record.operation)
        || typeof record.originalExists !== 'boolean'
        || typeof record.newExists !== 'boolean'
        || record.newExists !== (record.operation === 'publish')
        || (!record.newExists && !record.originalExists)
        || (record.originalExists ? !validDigest(record.originalDigest) : record.originalDigest !== null)
        || (record.newExists ? !validDigest(record.newDigest) : record.newDigest !== null)
        || !validPath(record.temp) || !record.temp.startsWith(`${record.target}.catalog-temp-`)
        || (record.originalExists
          ? !validPath(record.backup) || !record.backup.startsWith(`${record.target}.catalog-backup-`)
          : record.backup !== null)) {
      throw new Error('Invalid Agent catalog recovery record.');
    }
    if (record.target === snapshotTarget || record.target === catalogTarget) {
      if (!record.newExists) throw new Error('Invalid Agent catalog recovery target.');
    } else {
      if (!record.target.startsWith(iconPrefix) || !record.target.endsWith('.svg')) {
        throw new Error('Invalid Agent catalog recovery target.');
      }
      validateIconKey('recovery', record.target.slice(iconPrefix.length, -4));
      if (record.newExists) publishedIcons += 1;
    }
    seen.add(record.target);
  }
  if (!seen.has(snapshotTarget) || !seen.has(catalogTarget) || publishedIcons !== BUILTIN_AGENT_IDS.length) {
    throw new Error('Incomplete Agent catalog recovery journal.');
  }
}

async function readPublicationState(root, target) {
  try {
    return { exists: true, digest: await fileDigest(resolve(root, target)) };
  } catch (error) {
    if (error.code === 'ENOENT') return { exists: false, digest: null };
    throw error;
  }
}

function matchesPublicationState(state, record, version) {
  return state.exists === record[`${version}Exists`] && state.digest === record[`${version}Digest`];
}

async function verifyPublicationState(root, records, version) {
  for (const record of records) {
    if (!matchesPublicationState(await readPublicationState(root, record.target), record, version)) {
      throw new Error(`Agent catalog ${version} set digest mismatch: ${record.target}`);
    }
  }
}

function publicationJournalDigest({ schemaVersion, phase, records }) {
  return sha256(JSON.stringify({ schemaVersion, phase, records }));
}

async function writePublicationJournal(path, phase, records) {
  const journal = { schemaVersion: publicationJournalSchemaVersion, phase, records };
  journal.digest = publicationJournalDigest(journal);
  await writeAtomicFile(path, `${JSON.stringify(journal, null, 2)}\n`);
}

async function main() {
  const offline = process.argv.includes('--offline');
  const catalog = await generateAgentCatalog({ offline });
  const digest = sha256(JSON.stringify(catalog, null, 2));
  console.log(`Prepared ${catalog.agents.length} Agent templates from ACP Registry ${catalog.source.officialRegistry.registryVersion} (${digest.slice(0, 12)}).`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  });
}
