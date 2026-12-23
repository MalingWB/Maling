import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const loader = new URL('../src/workflow_dependency/runner/unix_node_entry.mjs', import.meta.url).href;
// Exercise the same argv/checked-byte handoff on hosts where spawn cannot pass
// an additional file descriptor: open the fixture descriptor inside the child.
const start = `import { openSync } from 'node:fs'; const fd=openSync(process.argv[2],'r'); process.argv[2]=String(fd); await import(${JSON.stringify(loader)});`;
for (const ext of ['mjs', 'cjs']) {
  test(`verified ${ext} entry keeps its module origin and literal argv`, t => {
    const dir = mkdtempSync(join(tmpdir(), 'entry-origin-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const entry = join(dir, `service.${ext}`);
    const snapshot = join(dir, 'verified.bin');
    writeFileSync(entry, 'throw Error("wrong source");');
    writeFileSync(join(dir, 'helper.cjs'), "module.exports = 'installed-helper';");
    const prefix = ext === 'mjs' ? "import helper from './helper.cjs'; if(import.meta.main === false) throw Error('not the ESM main');" : "if(require.main !== module) throw Error('not main'); const helper=require('./helper.cjs');";
    writeFileSync(snapshot, `${prefix} console.log(JSON.stringify([helper, process.argv.slice(1)]));`);
    const arg = 'argument with spaces & symbols';
    const result = spawnSync(process.execPath, ['--import', `data:text/javascript,${encodeURIComponent(start)}`, '--', entry, snapshot, arg], { cwd: tmpdir(), encoding: 'utf8', windowsHide: true, timeout: 10000 });
    assert.equal(result.status, 0, result.error?.message ?? result.stderr);
    assert.deepEqual(JSON.parse(result.stdout), ['installed-helper', [entry, arg]]);
  });
}
