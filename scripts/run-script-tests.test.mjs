import assert from 'node:assert/strict';
import { execFileSync, execSync, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';

const root = resolve(import.meta.dirname, '..');

test('the npm manifest includes every tracked script and theme SDK test exactly once', () => {
  const options = { cwd: root, encoding: 'utf8', windowsHide: true };
  const files = JSON.parse(execSync('npm run --silent test:scripts -- --list', options));
  const tracked = execFileSync('git', [
    'ls-files', '-z', '--', ':(glob)scripts/**/*.test.mjs', 'theme-sdk/build.test.mjs',
  ], options).split('\0').filter(Boolean).sort();
  const selected = new Set(files);
  assert.deepEqual(files, [...selected].sort());
  assert.ok(selected.has('theme-sdk/build.test.mjs'));
  assert.ok(selected.has('scripts/prepare-agent-catalog.test.mjs'));
  assert.ok(selected.has('scripts/agent-catalog-build-gate.test.mjs'));
  assert.deepEqual(tracked.filter(file => !selected.has(file)), []);
  if (process.env.CI === 'true') assert.deepEqual(files, tracked);
});

test('listing and executing use the same recursive scope and propagate test failures', t => {
  const fixture = mkdtempSync(join(tmpdir(), 'gold-band-script-tests-'));
  t.after(() => rmSync(fixture, { recursive: true, force: true }));
  for (const directory of ['scripts/diagnostics/nested', 'scripts/node_modules/vendor', 'theme-sdk']) {
    mkdirSync(join(fixture, directory), { recursive: true });
  }
  const runner = 'scripts/run-script-tests.mjs';
  copyFileSync(join(root, runner), join(fixture, runner));
  const nested = 'scripts/diagnostics/nested/new test.test.mjs';
  const theme = 'theme-sdk/build.test.mjs';
  const marker = join(fixture, 'executed');
  writeFileSync(join(fixture, nested), "import { appendFileSync } from 'node:fs'; appendFileSync('executed', 'nested\\n');");
  writeFileSync(join(fixture, theme), "import { appendFileSync } from 'node:fs'; appendFileSync('executed', 'theme\\n');");
  writeFileSync(join(fixture, 'scripts/node_modules/vendor/ignored.test.mjs'), "throw Error('vendor test was selected');");

  const env = { ...process.env };
  delete env.NODE_TEST_CONTEXT;
  const options = { cwd: fixture, env, encoding: 'utf8', windowsHide: true };
  const list = execFileSync(process.execPath, [runner, '--list'], options);
  assert.deepEqual(JSON.parse(list), [nested, theme]);
  assert.equal(existsSync(marker), false);
  execFileSync(process.execPath, [runner], options);
  assert.deepEqual(readFileSync(marker, 'utf8').trimEnd().split('\n').sort(), ['nested', 'theme']);
  writeFileSync(join(fixture, nested), "throw Error('expected fixture failure');");
  const failed = spawnSync(process.execPath, [runner], options);
  assert.ifError(failed.error);
  assert.equal(failed.status, 1);
  assert.match(failed.stdout, /expected fixture failure/);
});
