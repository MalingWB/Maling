// Synthetic Windows desktop shutdown test. The only state read or written by
// this adapter lives under the unique root created by --prepare.
import { blake3 } from '@noble/hashes/blake3.js';
import { spawn } from 'node:child_process';
import { appendFileSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';
import { basename, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createInterface } from 'node:readline';

const [, , action, directory, mode, number, generation] = process.argv;
const script = fileURLToPath(import.meta.url);
const root = resolve(directory);
const scenarios = ['normal', 'blocked-reply', 'unresponsive'];
if (!scenarios.includes(mode)) throw new Error('unknown fixture mode');
if (!/^acp-shutdown-[a-f0-9]{32}$/.test(basename(root))) throw new Error('not a fixture directory');

if (action === '--prepare') {
  const exe = readFileSync(generation);
  if (!exe.includes('ACP isolated validation') || !exe.includes('local.gold-band.acp-test-1214'))
    throw new Error('Requires isolated Tauri identifier and test title');
  mkdirSync(root);
  const home = join(root, '.gold-band');
  mkdirSync(home);
  const workspacePath = join(root, 'workspace');
  mkdirSync(join(workspacePath, '.gold-band'), { recursive: true });
  const normalized = workspacePath.toLowerCase().replaceAll('\\', '/');
  const projectId = normalized.replace(/[^a-z0-9._]+/g, '-').slice(-70).replace(/^-/, '')
    + '--' + Buffer.from(blake3(Buffer.from(normalized))).toString('hex').slice(0, 8);
  const agents = {};
  for (let index = 0; index < Number(number); index++) {
    agents['fixture-' + index] = {
      adapter: {
        command: process.execPath, displayName: 'Shutdown fixture ' + index,
        args: [script, '--adapter', root, mode, String(index), '0'], env: {},
      },
      primaryAgentDir: '.synthetic', executablePath: process.execPath,
    };
  }
  writeFileSync(join(home, 'settings.json'), JSON.stringify({
    onboarding: { status: 'existing-install' }, desktopLanguage: 'en', settingsSchemaVersion: 14,
    desktopMetricsEnabled: false, desktopMulticaEnabled: false, agents, logLevel: 'debug',
  }));
  writeFileSync(join(home, 'state.json'), JSON.stringify({
    conversationWorkspaces: [{ workspacePath, name: 'Synthetic', projectId, addedAt: '1797250700Z' }],
    conversationRunModes: { [projectId]: { mode: 'direct', directConfig: { agentType: 'fixture-0' } } },
    lastConversationWorkspace: projectId,
  }));
} else if (action === '--adapter') {
  // The harness opens the same files with FileShare.None. A live marker must
  // be locked before WM_CLOSE, and unlocked before the watchdog can fire.
  const marker = join(root, 'adapter-' + number + '-' + generation + '.lease');
  const fd = openSync(marker, 'wx');
  writeFileSync(fd, String(process.pid));
  setTimeout(() => {
    writeFileSync(marker + '.expired', '');
    process.exit(90);
  }, 60000);
  if (Number(generation) < 2) {
    spawn(process.execPath, [script, action, root, mode, number, String(Number(generation) + 1)], {
      cwd: root, stdio: ['ignore', 'inherit', 'inherit'], windowsHide: true,
    });
  }
  if (generation === '0') {
    while (!existsSync(join(root, 'adapter-' + number + '-2.lease'))) await delay(5);
    const mark = label => appendFileSync(join(root, 'steps-' + number), label + '\n');
    const send = frame => console.log(JSON.stringify({ jsonrpc: '2.0', ...frame }));
    for await (const line of createInterface({ input: process.stdin })) {
      const request = JSON.parse(line);
      if (request.id == null) continue;
      mark(request.method);
      if (mode === 'unresponsive') break;
      if (mode === 'blocked-reply') {
        process.stdin.pause();
        process.stdin.once('data', chunk => {
          process.stdin.pause();
          if (chunk[0] === 123) mark('reply-started');
        });
        process.stdout.write(JSON.stringify({
          jsonrpc: '2.0', method: 'fixture/unsupported', id: 'x'.repeat(1024 * 1024),
        }) + '\n', () => process.stdin.resume());
        // Keep the pipe open without consuming the synchronous reply.
        await new Promise(() => {});
      }
      const result = request.method === 'initialize'
        ? { protocolVersion: 1, agentCapabilities: { sessionCapabilities: { close: {}, delete: {} } } }
        : request.method === 'session/new' ? { sessionId: 'synthetic' } : {};
      send({ id: request.id, result });
      if (request.method === 'session/new') {
        send({ method: 'session/update', params: {
          sessionId: 'synthetic', update: { sessionUpdate: 'available_commands_update', availableCommands: [] },
        } });
      }
    }
  }
} else {
  throw new Error('missing fixture action');
}
