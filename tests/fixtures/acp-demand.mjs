// Local ACP fixture for both Rust integration tests and isolated desktop runs.
import { appendFileSync, existsSync } from 'node:fs';
import { createInterface } from 'node:readline';
const [, , counter, mode] = process.argv;
const id = 'probe-' + process.pid;
const mark = label => appendFileSync(counter, JSON.stringify([Date.now(), id, label]) + '\n');
const send = value => console.log(JSON.stringify({ jsonrpc: '2.0', ...value }));
mark('spawn');
for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line);
  if (request.id == null) continue;
  mark(request.method);
  if (mode === 'cwd' && request.method === 'session/new') mark(request.params.cwd);
  if (mode === 'hold-session' && request.method === 'session/new') {
    const deadline = Date.now() + 20_000;
    while (!existsSync(counter + '.release') && Date.now() < deadline) {
      await new Promise(resolve => setTimeout(resolve, 10));
    }
  }
  if (mode === 'failure') {
    send({ id: request.id, error: { code: -32603, message: 'synthetic' } });
    continue;
  }
  if (mode === 'backpressure' && request.method === 'session/new') {
    // Do not drain the large deletion request until the test has checked
    // whether the last waiter leaving actually frees its execution slot.
    process.stdin.once('data', () => {
      process.stdin.pause();
      mark('blocked');
    });
    send({ id: request.id, result: {
      sessionId: 'x'.repeat(256 * 1024),
      configOptions: [{ id: 'model', category: 'model', type: 'select', name: 'Model',
        currentValue: 'target', options: [{ value: 'target', name: 'Target' }] }],
    } });
    const rescue = Date.now() + 20_000;
    while (!existsSync(counter + '.release') && Date.now() < rescue) {
      await new Promise(resolve => setTimeout(resolve, 25));
    }
    process.stdin.resume();
    continue;
  }
  const result = request.method === 'initialize'
    ? { protocolVersion: 1, agentCapabilities: { sessionCapabilities: { close: {}, delete: {} } } }
    : request.method === 'session/new' ? { sessionId: id } : {};
  send({ id: request.id, result });
  if (request.method === 'session/new' && mode !== 'silent') {
    send({ method: 'session/update', params: { sessionId: id, update: {
      sessionUpdate: 'available_commands_update',
      availableCommands: mode === 'invalid' ? [{ name: 'two words' }] : [],
    } } });
  }
}
