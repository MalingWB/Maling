// Entry bootstrap for Node's stdio service, not a model prompt. Keep the URL
// of the approved installation for both package resolution and relative imports.
import Module, { createRequire, register } from 'node:module';
import { readFileSync, closeSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { dirname } from 'node:path';

const filename = process.argv[1];
const [fd] = process.argv.splice(2, 1);
const entry = pathToFileURL(filename).href;
const source = readFileSync(Number(fd), 'utf8');
closeSync(Number(fd));
// Node 18's asynchronous load hook does not replace CJS sources. Compile
// verified CJS with its actual filename/require paths rather than reading it back.
const runCjs = () => {
  delete globalThis[key];
  const main = new Module('.');
  main.filename = filename;
  main.path = dirname(filename);
  main.paths = Module._nodeModulePaths(main.path);
  createRequire(entry).cache[filename] = main;
  process.mainModule = main;
  main._compile(source, filename);
  main.loaded = true;
};
const key = Symbol.for('gold-band.verified-cjs-entry');
globalThis[key] = runCjs;
const hooks = `
let entry, filename, source, format;
export function initialize(data) { ({entry, filename, source} = data); }
export async function resolve(spec, context, next) {
  // Node resolves the main path before invoking the loader on some versions.
  // A redirected main must never fall through to the ordinary loader.
  if (!context.parentURL && spec !== entry && spec !== new URL(entry).pathname && spec !== filename) throw new Error('Entry location changed');
  if (context.parentURL && spec !== entry) return next(spec, context);
  const resolved = await next(spec, context);
  if (resolved.url !== entry) throw new Error('Entry location changed');
  format = resolved.format;
  return {url:entry, format:'module', shortCircuit:true};
}
export function load(url, context, next) {
  if (url !== entry) return next(url, context);
  if (format !== 'module' && format !== 'commonjs') throw new Error('Unsupported entry format');
  return {format:'module', source:format === 'commonjs' ? "globalThis[Symbol.for('gold-band.verified-cjs-entry')]()" : source, shortCircuit:true};
}`;
register(`data:text/javascript,${encodeURIComponent(hooks)}`, { parentURL: entry, data: {entry, filename, source} });
// Node now starts its actual main module; import.meta.main and require.main
// retain their ordinary meanings.
