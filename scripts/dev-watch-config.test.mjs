import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test, { after, before } from 'node:test';

import { repoRoot } from './channel-config.mjs';
import { generateAgentCatalog } from './prepare-agent-catalog.mjs';

const ignoreFile = join(repoRoot, '.taurignore');
// A Git hook may pass the caller's repository or index to the test process.
const gitEnv = { ...process.env, GIT_DIR: undefined, GIT_WORK_TREE: undefined, GIT_INDEX_FILE: undefined };
let isolatedRepository;

before(() => {
  isolatedRepository = mkdtempSync(join(tmpdir(), 'gold-band-dev-watch-'));
  const result = spawnSync('git', ['init', '--quiet'], {
    cwd: isolatedRepository, env: gitEnv, windowsHide: true,
    encoding: 'utf8',
    shell: false,
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(result.stderr || `git init exited with status ${result.status}`);
  }
});

after(() => {
  rmSync(isolatedRepository, { recursive: true, force: true });
});

function isIgnoredByTauri(relativePath) {
  const result = spawnSync(
    'git',
    ['-c', `core.excludesFile=${ignoreFile}`, 'check-ignore', '--no-index', relativePath],
    {
      cwd: isolatedRepository, env: gitEnv, windowsHide: true,
      encoding: 'utf8',
      shell: false,
    },
  );

  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0 && result.status !== 1) {
    throw new Error(result.stderr || `git check-ignore exited with status ${result.status}`);
  }

  return result.status === 0;
}

test('Tauri dev watcher ignores documentation-only changes', () => {
  for (const path of [
    'docs/gold-band/product-design.md',
    'docs/nested/README.md',
    'README.md',
    'README.en.md',
  ]) {
    assert.equal(isIgnoredByTauri(path), true, `${path} should be ignored`);
  }
});

test('Tauri dev watcher keeps runtime and build inputs observable', () => {
  for (const path of [
    'Cargo.toml',
    'src/lib.rs',
    'src-tauri/src/main.rs',
    'web/src/main.tsx',
    'package.json',
  ]) {
    assert.equal(isIgnoredByTauri(path), false, `${path} should remain observable`);
  }
});

test('checking out with autocrlf does not invalidate generated Agent build inputs', async () => {
  const root = isolatedRepository;
  for (const path of [
    '.gitattributes', 'configs/agent-catalog-policy.json', 'resources/acp-registry-local.json',
    'resources/acp-registry.snapshot.json', 'web/public/agent-icons',
  ]) {
    cpSync(join(repoRoot, path), join(root, path), { recursive: true });
  }
  const options = { repoRoot: root, offline: true };
  await generateAgentCatalog(options);
  const outputs = ['resources/agent-catalog.json', 'resources/acp-registry.snapshot.json'];
  const git = (...args) => execFileSync('git', ['-c', 'core.autocrlf=true', ...args], {
    cwd: root, env: gitEnv, windowsHide: true,
  });
  git('-c', 'core.safecrlf=false', 'add', '--force', '--', ...outputs);
  for (const path of outputs) rmSync(join(root, path));
  git('checkout-index', '--', ...outputs);

  const replaced = [];
  await generateAgentCatalog({ ...options, hooks: { afterReplace: record => replaced.push(record.target) } });
  assert.deepEqual(replaced, []);
});
