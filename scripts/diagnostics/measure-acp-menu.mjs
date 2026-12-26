// Run from repository root after npm run web:build. This independent browser
// test builds the actual menu, controller and catalog hook in production mode.
// Only the IPC boundary receives precomputed records. No desktop startup,
// filesystem scan or Tauri IPC latency is attributed to these measurements.
import { build } from 'esbuild';
import { execFileSync } from 'node:child_process';
import { readFileSync, readdirSync, existsSync } from 'node:fs';
import { createServer } from 'node:http';
import path from 'node:path';

const baseline = process.argv[2] ?? '6c1f83d8';
if (!/^[a-f0-9]{8,40}$/i.test(baseline)) throw new Error('Expected a commit hash');
const assets = 'web/dist/assets';
const style = readdirSync(assets).find(file => /^styles-.*\.css$/.test(file));
if (!style) throw new Error('Build the production frontend first');
const files = new Map([['/app.css', ['text/css', readFileSync(path.join(assets, style))]]]);

for (const variant of ['baseline', 'candidate']) {
  const bundle = await build({
    entryPoints: ['scripts/diagnostics/menu-view.jsx'],
    alias: { '@': path.resolve('web/src') },
    bundle: true, minify: true, write: false, jsx: 'automatic', target: 'safari15.4',
    define: { 'process.env.NODE_ENV': '"production"', __VARIANT__: JSON.stringify(variant) },
    plugins: [{
      name: 'fixture-boundary',
      setup(api) {
        api.onResolve({ filter: /^@\/api(\/shared)?$/ }, () => ({ path: 'ipc', namespace: 'fixture' }));
        api.onLoad({ filter: /.*/, namespace: 'fixture' }, () => ({
          contents: [
            'export const isTauriRuntime = () => false;',
            'export const getAgentCommandCatalog = (...args) => window.readFixture(...args);',
            'const fail = () => { throw Error("Unexpected unrelated request"); };',
            'export { fail as probeAgent, fail as cancelAgentProbe, fail as listWorkspaceDirectory, fail as searchWorkspaceFiles };',
          ].join('\n'),
        }));
        if (variant === 'baseline') {
          api.onLoad({ filter: /[\\/]web[\\/]src[\\/].+\.tsx?$/ }, args => {
            const source = path.relative(process.cwd(), args.path).replaceAll('\\', '/');
            const contents = execFileSync('git', ['show', baseline + ':' + source], { windowsHide: true });
            return { contents, loader: source.endsWith('.tsx') ? 'tsx' : 'ts' };
          });
        }
      },
    }],
  });
  files.set('/' + variant + '.js', ['text/javascript', bundle.outputFiles[0].contents]);
  files.set('/' + variant, ['text/html; charset=utf-8',
    '<!doctype html><meta charset="utf-8"><title>ACP menu ' + variant +
    '</title><link rel="stylesheet" href="/app.css"><main style="max-width:740px;margin:64px auto"></main><script src="/' +
    variant + '.js"></script>']);
}

const server = createServer((request, response) => {
  const asset = files.get(request.url);
  if (!asset) { response.writeHead(404).end(); return; }
  response.writeHead(200, { 'content-type': asset[0], 'cache-control': 'no-store' });
  response.end(asset[1]);
});
server.listen(0, '127.0.0.1', () => {
  console.log('Open http://127.0.0.1:' + server.address().port + '/baseline and /candidate');
  console.log('Run await window.measureMenu(100, 20), then 500 and 1000. Create ' + stop + ' to close.');
});
const stop = 'target/acp-menu-stop-' + process.pid;
const end = () => { server.closeAllConnections(); server.close(); };
const poll = setInterval(() => { if (existsSync(stop)) end(); }, 1000);
poll.unref();
setTimeout(end, 20 * 60 * 1000).unref();
