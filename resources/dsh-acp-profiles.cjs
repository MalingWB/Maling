// Runs in the installed DSH runtime. Only provider definitions cross profile boundaries.
const { join } = require('node:path');
const { createRequire } = require('node:module');
const { isDeepStrictEqual } = require('node:util');

const modelRowId = 'llm-pi-ai';
const modelPlugin = '@deepseek-ai/dsh-llm-pi-ai';
const sourceProfiles = ['desktop', 'web'];
const modelRow = { id: modelRowId, name: modelPlugin };
const activeFiberState = 2; // Cordis FiberState.ACTIVE is a TypeScript const enum.

function record(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function containsExpression(value) {
  const pending = [value];
  const visited = new Set();
  while (pending.length) {
    const item = pending.pop();
    if (!item || typeof item !== 'object' || visited.has(item)) continue;
    if (Object.hasOwn(item, '__jsExpr')) return true;
    visited.add(item);
    for (const child of Object.values(item)) pending.push(child);
  }
  return false;
}

function externalProviders(boot, home, profile) {
  const file = join(boot.resolveProfileDir(profile, home), boot.PROFILE_PATCH_FILENAME);
  const patches = boot.loadOptionalPatches('dsh', file) ?? [];
  // Start with the stock row. Other plugins, insertions and expressions belong to their own app.
  const overrides = patches.filter(patch => patch.id === modelRowId && !patch.insert);
  const [row] = boot.composeEntries([[{ insert: [modelRow] }], overrides]);
  if (row.disabled || row.config == null) return {};
  if (!record(row.config) || Object.hasOwn(row.config, '__jsExpr')) throw new Error('invalid model row');
  const providers = row.config.providers ?? {};
  if (!record(providers) || Object.hasOwn(providers, '__jsExpr')) throw new Error('invalid providers');
  return providers;
}

function mergeProviders(active, sources, validate, report, registered = new Set()) {
  const additions = new Map();
  const conflicts = new Set();
  for (const [profile, providers] of sources) {
    for (const [provider, definition] of Object.entries(providers)) {
      if (registered.has(provider) || Object.hasOwn(active, provider) || conflicts.has(provider)) continue;
      const previous = additions.get(provider);
      if (previous && !isDeepStrictEqual(previous.definition, definition)) {
        additions.delete(provider);
        conflicts.add(provider);
        report('dsh.provider-conflict', { provider, profiles: [previous.profile, profile] });
        continue;
      }
      if (!previous) additions.set(provider, { profile, definition });
    }
  }
  const candidates = [];
  for (const [provider, { profile, definition }] of additions) {
    if (!provider || !record(definition) || containsExpression(definition)) {
      report('dsh.provider-invalid', { provider, profile });
    } else candidates.push([provider, definition]);
  }
  if (!candidates.length) return active;
  const accepted = Object.fromEntries(candidates);
  try {
    validate(accepted);
  } catch {
    // The normal path validates once. Ask the same native validator to isolate a bad route.
    for (const [provider, definition] of candidates) {
      try {
        validate({ [provider]: definition });
      } catch {
        delete accepted[provider];
        report('dsh.provider-invalid', { provider, profile: additions.get(provider).profile });
      }
    }
  }
  return Object.keys(accepted).length ? { ...active, ...accepted } : active;
}

function readSources(boot, home, report) {
  const sources = [];
  for (const profile of sourceProfiles) {
    try {
      sources.push([profile, externalProviders(boot, home, profile)]);
    } catch {
      report('dsh.profile-unreadable', { profile });
    }
  }
  return sources;
}

function report(code, params) {
  process.stderr.write(JSON.stringify({ dshModelDiagnostic: { code, params } }) + '\n');
}

// At activation DSH has applied every native layer and installed the model plugin's
// config validator. Use the same volatile update as DSH's live model settings.
function configureModels(ctx, boot, home) {
  const unsubscribe = ctx.on('internal/status', fiber => {
    const entry = fiber.entry;
    if (fiber.state !== activeFiberState || entry?.fiber?.ctx.fiber !== fiber ||
        entry.options.id !== modelRowId || entry.options.name !== modelPlugin) return;
    unsubscribe();
    // Cordis 4.1 separates the resolved plugin config from its raw loader input.
    const active = (fiber.effectiveConfig ?? fiber.config).providers.get();
    const providers = mergeProviders(active, readSources(boot, home, report), definitions => {
      const candidate = { providers: definitions };
      if (typeof fiber.resolveConfig === 'function') fiber.resolveConfig(candidate);
      else fiber.ctx.waterfall(fiber, 'internal/config', candidate, () => candidate);
    }, report, new Set(fiber.ctx.llm.listProviders().map(route => route.id)));
    if (providers !== active) {
      entry.update({ config: { ...entry.options.config, providers } })
        .catch(() => report('dsh.provider-update-failed', {}));
    }
  }, { global: true });
}

async function launch(installAnchor) {
  const dsh = createRequire(installAnchor);
  const boot = dsh('@deepseek-ai/dsh-app-boot');
  const cli = dsh('@deepseek-ai/dsh/profile-boot');
  const home = dsh('@deepseek-ai/dsh-home-paths').resolveDshHome();
  const environment = boot.loadLayeredEnv('dsh');
  const profile = cli.prepareProfile('acp');
  const context = {
    name: profile.name, dir: profile.dir, patchPath: profile.patchPath, installAnchor,
    cwd: process.cwd(), home, startedBundles: profile.layers.map(layer => layer.packageName),
    overlays: [], telemetryDisabledEnv: process.env.DSH_TELEMETRY_DISABLED,
  };
  const resolution = await boot.createRuntimeResolution({ installAnchor, profile });
  const { DSH_LAUNCH_ENVIRONMENT_KEY } = dsh('@deepseek-ai/dsh-launch-environment');
  const { provideCmdline } = dsh('@deepseek-ai/dsh-cmdline');
  const { installProxyFromEnvironment } = dsh('@deepseek-ai/dsh-http-proxy');
  const disposeProxy = await installProxyFromEnvironment(environment, () => report('dsh.proxy-warning', {}));
  let root, disposing;
  function dispose() {
    return disposing ??= (async () => {
      try { await root?.fiber.dispose(); } finally { await disposeProxy(); }
    })();
  }
  function exit(code) {
    const deadline = setTimeout(() => process.exit(code), 5000);
    deadline.unref();
    dispose().then(() => process.exit(code), () => process.exit(1));
  }
  process.once('SIGINT', () => exit(130));
  process.once('SIGTERM', () => exit(0));
  boot.installFailLoud('dsh', process, dispose);
  const ready = new AbortController();
  try {
    await boot.boot('dsh', join(profile.dir, cli.PROFILE_ROOT_FILENAME),
      boot.readProfilePatches('dsh', context, profile), async ctx => {
        root = ctx;
        ctx.provide('profileContext', context);
        ctx.provide(DSH_LAUNCH_ENVIRONMENT_KEY, environment);
        await ctx.plugin(boot.PluginPackages, { resolution });
        configureModels(ctx, boot, home);
        provideCmdline(ctx, { args: [], exit, ready: { onReady(listener) {
          if (ready.signal.aborted) listener();
          else ready.signal.addEventListener('abort', listener, { once: true });
          return () => ready.signal.removeEventListener('abort', listener);
        } } });
      });
    ready.abort();
  } catch (error) {
    await dispose();
    throw error;
  }
}

module.exports = { mergeProviders, readSources, configureModels, launch };
