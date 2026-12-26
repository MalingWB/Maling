import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));

test('Cargo rejects an invalid final embedded catalog on an incremental build', (t) => {
  const target = join(root, 'target');
  mkdirSync(target, { recursive: true });
  const dir = mkdtempSync(join(target, 'catalog-gate-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  mkdirSync(join(dir, 'src'));
  mkdirSync(join(dir, 'resources'));

  // Exercise the real package build script and its locked host dependencies,
  // without compiling or mutating the desktop application in this checkout.
  const sections = readFileSync(join(root, 'Cargo.toml'), 'utf8').split(/(?=^\[)/m);
  const manifest = sections.filter((s) => /^\[(package|build-dependencies)\]/.test(s)).join('');
  writeFileSync(join(dir, 'Cargo.toml'), `${manifest}\n[workspace]\n`);
  writeFileSync(join(dir, 'src/lib.rs'), '');
  for (const file of ['Cargo.lock', 'src/agent_catalog.rs', 'src/platform.rs', 'resources/agent-catalog.json']) {
    copyFileSync(join(root, file), join(dir, file));
  }
  if (existsSync(join(root, 'build.rs'))) copyFileSync(join(root, 'build.rs'), join(dir, 'build.rs'));

  // Reuse the build script across both checks, but keep its embedded catalog local to this fixture.
  const fixtureTarget = join(dir, 'target');
  const env = {
    ...process.env,
    CARGO_TARGET_DIR: fixtureTarget,
    CARGO_BUILD_TARGET_DIR: fixtureTarget,
    CARGO_BUILD_BUILD_DIR: fixtureTarget,
  };
  const check = () => spawnSync('cargo', ['check', '--quiet'], {
    cwd: dir,
    env,
    encoding: 'utf8',
    windowsHide: true,
  });
  const valid = check();
  assert.equal(valid.status, 0, valid.error?.message ?? valid.stderr);
  assert.ok(existsSync(join(fixtureTarget, 'debug', 'build')), 'Cargo must build inside this fixture');

  const catalogPath = join(dir, 'resources/agent-catalog.json');
  const catalog = JSON.parse(readFileSync(catalogPath, 'utf8'));
  catalog.agents[0].command = '';
  writeFileSync(catalogPath, JSON.stringify(catalog));
  const invalid = check();
  assert.notEqual(invalid.status, 0, 'Cargo accepted an embedded catalog with an empty launch command');
  assert.match(invalid.stderr, /has an empty launch command/);
});
