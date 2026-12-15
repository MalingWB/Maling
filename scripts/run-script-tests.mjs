import { spawnSync } from 'node:child_process';
import { globSync } from 'node:fs';
import { resolve, sep } from 'node:path';
import { parseArgs } from 'node:util';

const { values } = parseArgs({ options: { list: { type: 'boolean' } } });
const root = resolve(import.meta.dirname, '..');
const files = globSync('scripts/**/*.test.mjs', {
  cwd: root,
  exclude: ['**/node_modules', '**/node_modules/**'],
}).map(file => file.replaceAll(sep, '/'));
files.push('theme-sdk/build.test.mjs');
files.sort();

if (values.list) {
  console.log(JSON.stringify(files));
} else {
  const result = spawnSync(process.execPath, ['--test', '--test-concurrency=1', ...files], {
    cwd: root,
    stdio: 'inherit',
    windowsHide: true,
  });
  if (result.error) throw result.error;
  process.exitCode = result.status ?? 1;
}
