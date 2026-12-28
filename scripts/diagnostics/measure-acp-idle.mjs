import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { blake3 } from '@noble/hashes/blake3.js';

const root = path.resolve(process.argv[2]);
assert.match(path.basename(root), /^acp-idle-[a-f0-9]{32}$/);
const exe = fs.readFileSync(process.argv[3]);
assert(
  exe.includes('ACP isolated validation') && exe.includes('local.gold-band.acp-test-1214'),
  'Requires a separate Tauri identifier and validation title',
);
const home = path.join(root, '.gold-band');
fs.mkdirSync(home);
const workspaces = ['one', 'two'].map(name => {
  const workspacePath = path.join(root, name);
  fs.mkdirSync(path.join(workspacePath, '.gold-band'), { recursive: true });
  const norm = workspacePath.toLowerCase().replaceAll('\\', '/');
  const projectId = norm.replace(/[^a-z0-9._]+/g, '-').slice(-70).replace(/^-/, '') + '--'
    + Buffer.from(blake3(Buffer.from(norm))).toString('hex').slice(0, 8);
  return { workspacePath, name, projectId, addedAt: '1797250700Z' };
});
const fixture = fileURLToPath(new URL('../../tests/fixtures/acp-demand.mjs', import.meta.url));
const agents = Object.fromEntries(['empty', 'failure'].map(mode => ['fixture-' + mode, {
  adapter: {
    command: process.execPath,
    displayName: 'Fixture ' + mode,
    args: [fixture, path.join(root, 'counter.jsonl'), mode],
    env: {},
  },
  primaryAgentDir: '.synthetic',
}]));
fs.writeFileSync(path.join(home, 'settings.json'), JSON.stringify({
  onboarding: { status: 'existing-install' }, desktopLanguage: 'en', settingsSchemaVersion: 14,
  desktopMetricsEnabled: false, desktopMulticaEnabled: false, agents, logLevel: 'debug',
}));
fs.writeFileSync(path.join(home, 'state.json'), JSON.stringify({
  conversationWorkspaces: workspaces, lastConversationWorkspace: workspaces[1].projectId,
}));
