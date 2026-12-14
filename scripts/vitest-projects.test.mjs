import assert from 'node:assert/strict';
import { globSync } from 'node:fs';
import { relative, resolve, sep } from 'node:path';
import test from 'node:test';
import { createVitest } from 'vitest/node';

test('the Web suite assigns each test file once and loads i18n only in application tests', async t => {
  const root = resolve(import.meta.dirname, '..');
  const vitest = await createVitest('test', {
    root,
    config: resolve(root, 'web/vitest.config.ts'),
    watch: false,
  });
  t.after(() => vitest.close());

  const specs = await vitest.globTestSpecifications();
  const relativePath = file => relative(root, file).split(sep).join('/');
  const actual = specs.map(spec => relativePath(spec.moduleId)).sort();
  const expected = globSync('web/tests/**/*.test.{ts,tsx}', {
    cwd: root,
    exclude: ['**/node_modules/**', '**/.git/**'],
  }).map(file => file.split(sep).join('/')).sort();
  assert.ok(expected.some(file => file.startsWith('web/tests/logic/')), 'expected at least one pure logic test');
  assert.deepEqual(actual, expected);

  assert.deepEqual(vitest.projects.map(project => project.name).sort(), ['application', 'logic']);
  for (const project of vitest.projects) {
    const setup = project.config.setupFiles.map(relativePath);
    assert.deepEqual(setup, project.name === 'application' ? ['web/tests/setup-i18n.ts'] : []);
  }
  for (const spec of specs) {
    const file = relativePath(spec.moduleId);
    assert.equal(spec.project.name, file.startsWith('web/tests/logic/') ? 'logic' : 'application', file);
  }
});
