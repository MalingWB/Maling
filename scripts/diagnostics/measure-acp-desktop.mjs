// Only opens a WebView endpoint created under this pass's disposable private
// user-data directory. It never enumerates desktop applications or browsers.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { blake3 } from '@noble/hashes/blake3.js';

const [, , action, root, label, input, count, build] = process.argv;
const loc = (...parts) => path.join(root, ...parts);
const home = loc('.gold-band');
const workspacePath = loc('workspace');
const norm = workspacePath.toLowerCase().replaceAll('\\', '/');
const projectId = norm.replace(/[^a-z0-9._]+/g, '-').slice(-70).replace(/^-/, '') + '--'
  + Buffer.from(blake3(Buffer.from(norm))).toString('hex').slice(0, 8);
const health = loc('.gold-band', 'desktop', 'agent-diagnostics.json');
const catalog = loc('.gold-band', 'desktop', 'agent-command-catalogs.json');
const events = loc('events');
const log = loc('.gold-band', 'logs', 'runtime.log');
const cycles = () => fs.existsSync(log)
  ? fs.readFileSync(log, 'utf8').split('periodic agent maintenance cycle completed').length - 1 : 0;
const startupCompletions = () => fs.existsSync(log)
  ? fs.readFileSync(log, 'utf8').split('\n').filter(line =>
    line.includes('agent probe request completed') && line.includes('Startup')) : [];
const startupRequests = () => startupCompletions().length;
const probesStarted = () => fs.existsSync(log)
  ? fs.readFileSync(log, 'utf8').split('\n').filter(line =>
    line.includes('periodic agent diagnostics started') ||
    (line.includes('agent probe started') && line.includes('Startup'))).length : 0;
const skills = label === 'review' ? 1 : Number(label) || 0;
const custom = 'synthetic-custom';
const cold = ['all', 'partial', 'none'].includes(label);
const configured = cold ? 15 : 1;
const missing = { all: 15, partial: 7, none: 0, seed: 1 }[label] ?? 0;
const save = (file, value) => fs.writeFileSync(file, JSON.stringify(value));
const read = file => JSON.parse(fs.readFileSync(file, 'utf8'));
const markers = ext => fs.readdirSync(events).filter(name => name.endsWith(ext));
const summary = { build, label, configured, missing };
const elapsed = () => Date.now() - Number(input);
assert.match(path.basename(root), /^acp-measure-[a-f0-9]{32}$/);
assert(fs.existsSync(loc('agent.exe')) && fs.existsSync(loc('fixture-desktop.exe')));

function prepare() {
  if (label === 'all' || label === 'seed') {
    const exe = fs.readFileSync(input);
    assert(exe.includes('ACP isolated validation') && exe.includes('local.gold-band.acp-test-1214'),
      'Requires isolated Tauri identifier and test title');
    fs.mkdirSync(home);
    fs.mkdirSync(loc('workspace', '.gold-band'), { recursive: true });
    fs.mkdirSync(events);
    fs.writeFileSync(loc('test-home'), '');
    const builtin = read(new URL('../../resources/agent-catalog.json', import.meta.url)).agents;
    assert.equal(builtin.length, 14);
    const ids = [...(cold ? builtin.map(a => a.id) : []), custom];
    const agents = Object.fromEntries(ids.map(id => [id, {
      adapter: { command: loc('agent.exe'), displayName: 'Test ' + id, args: [], env: { ACP_TEST_AGENT: id } },
      primaryAgentDir: '.synthetic', executablePath: loc('agent.exe'),
    }]));
    save(loc('.gold-band', 'settings.json'), {
      onboarding: { status: 'existing-install' }, desktopLanguage: 'en', settingsSchemaVersion: 14,
      desktopMetricsEnabled: false, desktopMulticaEnabled: false, agents, logLevel: 'debug',
    });
    save(loc('.gold-band', 'state.json'), {
      conversationWorkspaces: [{ workspacePath, name: 'Synthetic', projectId, addedAt: '1797250700Z' }],
      conversationRunModes: { [projectId]: { mode: 'direct', directConfig: { agentType: custom } } },
      lastConversationWorkspace: projectId,
    });
  } else {
    assert(fs.existsSync(loc('test-home')));
    fs.renameSync(events, loc('previous-' + label));
    fs.mkdirSync(events);
    const observations = read(health);
    assert.equal(Object.keys(observations).length, configured);
    if (missing) {
      const removed = [custom, ...Object.keys(observations).filter(id => id !== custom).slice(0, missing - 1)];
      removed.forEach(id => delete observations[id]);
      save(health, observations);
    }
  }
  if (!skills) {
    fs.writeFileSync(loc('hold'), '');
    save(loc('previous-cycles'), cycles());
  }
  save(loc('previous-requests'), startupRequests());
  save(loc('previous-probes'), probesStarted());
  let bytes = 0;
  for (let i = 0; i < skills; i++) {
    const name = 'sample-' + i.toString().padStart(4, '0');
    const dir = loc('workspace', '.synthetic', 'skills', name);
    fs.mkdirSync(dir, { recursive: true });
    const header = '---\nname: ' + name + '\ndescription: synthetic command\n---\n';
    fs.writeFileSync(path.join(dir, 'SKILL.md'), header);
    bytes += Buffer.byteLength(header);
  }
  if (skills) save(loc('sizes'), { directories: skills, fileBytes: bytes });
  if (label === 'review') {
    const dir = loc('workspace', '.changed', 'skills', 'changed');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, 'SKILL.md'), '---\nname: changed\ndescription: changed policy\n---\n');
  }
}

async function waitFor(test, ms, title) {
  const until = Date.now() + ms;
  do {
    const value = await test();
    if (value) return value;
    await sleep(20);
  } while (Date.now() < until);
  throw new Error('Timed out waiting for ' + title);
}

async function connect() {
  const port = process.argv[8];
  assert.match(port, /^\d+$/);
  const origin = 'http://127.0.0.1:' + port;
  let observed;
  const page = await waitFor(async () => {
    const response = await fetch(origin + '/json/list').catch(error => { observed = error.cause?.code; return null; });
    if (!response) return;
    const views = await response.json();
    observed = views.map(v => [v.type, v.url]);
    return views.find(v => v.type === 'page' && /^https?:\/\/tauri\.localhost(?:\/|$)/.test(v.url));
  }, 10000, 'test application').catch(error => { console.error(observed); throw error; });
  const wsUrl = new URL(page.webSocketDebuggerUrl);
  assert.equal(wsUrl.host, '127.0.0.1:' + port);
  const socket = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
  let next = 0;
  async function evaluate(fn, ...args) {
    const expression = '(' + fn.toString() + ')(...' + JSON.stringify(args) + ')';
    const id = ++next;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('WebView2 response timeout')), 15000);
      socket.onmessage = ({ data }) => {
        const frame = JSON.parse(data);
        if (frame.id !== id) return;
        clearTimeout(timer);
        const error = frame.error ?? frame.result.exceptionDetails;
        if (error) reject(new Error(JSON.stringify(error)));
        else resolve(frame.result.result.value);
      };
      socket.send(JSON.stringify({ id, method: 'Runtime.evaluate', params: { expression, returnByValue: true, awaitPromise: true } }));
    });
  }
  return { evaluate, close: () => socket.close() };
}

function p95(samples) {
  return samples.toSorted((a, b) => a - b)[Math.ceil(samples.length * .95) - 1];
}

async function measureMenu(evaluate) {
  const samples = Number(count);
  const timings = [];
  const args = { agentType: custom, workspacePath, projectId, includeSkills: true };
  const limit = Math.min(skills + 1, 512);
  const modified = fs.existsSync(catalog) ? fs.statSync(catalog).mtimeMs : 0;
  for (let i = 0; i < samples; i++) {
    const values = await evaluate(async (args, limit) => {
      const input = [...document.querySelectorAll('textarea')].find(e => e.offsetWidth && !e.disabled);
      const change = value => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(input, value);
        input.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: value }));
      };
      const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
      const row = '[data-slash-group="agent"] [data-slash-index]';
      input.focus();
      change('');
      await frame();
      await frame();
      if (document.querySelector(row)) throw new Error('Previous menu remained open');
      const started = performance.now();
      let interactiveMs, completeMs;
      change('/');
      do {
        await frame();
        const rows = document.querySelectorAll(row);
        if (rows[0]?.offsetHeight && rows[0].textContent.includes('/canary')) {
          interactiveMs ??= performance.now() - started;
          if (rows.length === limit && rows[limit - 1].textContent.includes('/sample-')) {
            completeMs = performance.now() - started;
            break;
          }
        }
      } while (performance.now() - started < 4000);
      const failure = completeMs == null ? [document.querySelectorAll(row).length, document.querySelector(row)?.textContent, input.placeholder] : null;
      change('');
      await frame();
      const invoked = performance.now();
      const result = await window.__TAURI_INTERNALS__.invoke('get_agent_command_catalog', args);
      const scanIpcMs = performance.now() - invoked;
      return { interactiveMs, completeMs, failure, scanIpcMs, names: result.acpCommands?.map(c => c.name), returnedSkills: result.skillCommands.length };
    }, args, limit);
    assert.equal(values.failure, null, JSON.stringify(values));
    assert.deepEqual(values.names, ['canary']);
    assert.equal(values.returnedSkills, Math.min(skills, 512));
    timings.push(values);
  }
  Object.assign(summary, read(loc('sizes')), {
    samples, first: timings[0], launches: markers('.start').length,
    catalogWritten: !fs.existsSync(catalog) || fs.statSync(catalog).mtimeMs !== modified,
    interactiveP95: p95(timings.map(t => t.interactiveMs)),
    completeP95: p95(timings.map(t => t.completeMs)),
    scanIpcP95: p95(timings.map(t => t.scanIpcMs)),
  });
  console.log(JSON.stringify(summary));
  if (build === 'candidate') {
    assert.equal(summary.launches, 0);
    assert.equal(summary.catalogWritten, false);
  }
}

// Optional functional run. The only injected delay is delivery of a real
// update_agent response. Neither the response nor the native events are mocked.
async function review(evaluate) {
  const modified = fs.statSync(catalog).mtimeMs;
  const language = read(new URL('../../web/src/locales/en.json', import.meta.url));
  try {
    const menu = await evaluate(async agentType => {
      const api = window.__TAURI_INTERNALS__;
      const original = window.fetch;
      const reads = [], observations = [], policy = [], stop = [];
      const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
      const until = async (test, message) => {
        const start = performance.now();
        do {
          await frame();
          if (test()) return;
        } while (performance.now() - start < 5000);
        throw new Error('Missing ' + message);
      };
      const change = (input, value) => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(input, value);
        input.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: value }));
      };
      const state = window.__acpReview = { until, change, observations, async dispose() {
        state.release?.();
        window.fetch = original;
        for (const remove of stop) await remove();
        delete window.__acpReview;
      } };
      for (const [event, list] of [['gold-band://agent-registry-updated', observations], ['gold-band://agent-commands-updated', policy]]) {
        const handler = api.transformCallback(({ payload }) => {
          if (payload.agentType === agentType) list.push(payload);
        });
        const eventId = await api.invoke('plugin:event|listen', { event, handler, target: { kind: 'Any' } });
        stop.push(async () => {
          window.__TAURI_EVENT_PLUGIN_INTERNALS__.unregisterListener(event, eventId);
          await api.invoke('plugin:event|unlisten', { event, eventId });
        });
      }
      const catalogUrl = api.convertFileSrc('get_agent_command_catalog', 'ipc');
      const saveUrl = api.convertFileSrc('update_agent', 'ipc');
      window.fetch = async (url, options) => {
        if (url === catalogUrl) reads.push(JSON.parse(options.body).includeSkills);
        const response = await original.call(window, url, options);
        if (state.gate && url === saveUrl) {
          state.saved = await response.clone().json();
          await state.gate;
        }
        return response;
      };
      const composer = [...document.querySelectorAll('textarea')].find(e => e.offsetWidth && !e.disabled);
      const rows = () => [...document.querySelectorAll('[data-slash-group="agent"] [data-slash-index]')];
      const open = async skill => {
        composer.focus();
        change(composer, '/');
        await until(() => rows().length === 2 && rows()[0].textContent.includes('/canary')
          && rows()[1].textContent.includes('/' + skill), 'menu with ' + skill);
        change(composer, '');
        await until(() => !rows().length, 'closed menu');
        await frame();
      };
      await open('sample-0000');
      const first = reads.splice(0);
      const [agent] = (await api.invoke('get_agent_registry')).agents;
      const input = { ...agent, icon: agent.iconKey, projectPrimaryAgentDir: '.changed',
        env: Object.fromEntries(agent.env.map(e => [e.key, e.value])) };
      const next = await api.invoke('update_agent', { agentType, input });
      await until(() => policy.some(e => e.skillsOnly), 'Skills policy notification');
      await frame();
      const closed = reads.splice(0);
      await open('changed');
      return { first, closed, reopened: reads, previous: agent.launchGeneration, current: next.agents[0].launchGeneration };
    }, custom);
    assert.deepEqual(menu.first, [true]);
    assert.deepEqual(menu.closed, []);
    assert.deepEqual(menu.reopened, [true]);
    assert.equal(menu.previous, menu.current);
    assert.equal(markers('.start').length, 0);
    assert.equal(fs.statSync(catalog).mtimeMs, modified);
    fs.writeFileSync(loc('hold'), '');
    const saved = await evaluate(async (ui, save) => {
      const state = window.__acpReview;
      const { until, change } = state;
      history.pushState(null, '', '/agents');
      window.dispatchEvent(new PopStateEvent('popstate'));
      const button = text => [...document.querySelectorAll('button')].find(b => b.offsetWidth && b.textContent === text && !b.disabled);
      await until(() => button(ui.edit), 'Edit action');
      button(ui.edit).click();
      const args = () => [...document.querySelectorAll('label')].find(e => e.textContent.startsWith(ui.args))?.querySelector('textarea');
      await until(args, 'Arguments field');
      change(args(), '--synthetic');
      await until(() => button(save), 'Save action');
      state.gate = new Promise(resolve => { state.release = resolve; });
      button(save).click();
      await until(() => state.saved, 'native save response');
      return state.saved.agents[0];
    }, language.agentManagement, language.common.save);
    assert(saved.launchGeneration > menu.current);
    assert.equal(saved.diagnostic, null);
    await waitFor(() => markers('.blocked').length, 5000, 'synthetic probe after Save');
    fs.unlinkSync(loc('hold'));
    const healthy = await evaluate(async (generation, status) => {
      const { until, observations, release } = window.__acpReview;
      const observed = () => observations.find(a => a.launchGeneration === generation && a.diagnostic?.available);
      await until(observed, 'healthy registry event');
      const grid = () => document.querySelector('[data-slot="agent-card-grid"]');
      const visible = () => grid()?.textContent.includes('--synthetic')
        && [...grid().querySelectorAll('span')].some(e => e.textContent === status);
      await until(visible, 'updated Agent card before Save delivery');
      release();
      await until(() => !document.querySelector('[role="dialog"]'), 'closed editor');
      if (!visible()) throw new Error('Late Save erased the diagnostic');
      return observed().observationRevision;
    }, saved.launchGeneration, language.agentManagement.status.healthy);
    assert(healthy > saved.observationRevision);
    assert.equal(markers('.start').length, 1);
    console.log(JSON.stringify({ ...summary, menu, saveRevision: saved.observationRevision, healthyRevision: healthy }));
  } finally {
    if (fs.existsSync(loc('hold'))) fs.unlinkSync(loc('hold'));
    await evaluate(() => window.__acpReview?.dispose());
  }
}

async function measure() {
  assert(fs.existsSync(loc('test-home')));
  const { evaluate, close } = action === 'process' ? { close() {} } : await connect();
  try {
    if (evaluate) {
    await waitFor(() => evaluate(() => Boolean(window.__TAURI_INTERNALS__?.invoke)), 5000, 'Tauri bridge');
    const registry = await evaluate(async () => {
      const t = performance.now();
      const data = await window.__TAURI_INTERNALS__.invoke('get_agent_registry');
      return { ids: data.agents.map(a => a.agentType), ms: performance.now() - t };
    });
    assert.equal(registry.ids.length, configured);
    assert(registry.ids.includes(custom));
    Object.assign(summary, { summaryMs: registry.ms, launchToSummaryMs: elapsed() });
    try {
      await waitFor(() => evaluate(() => Boolean([...document.querySelectorAll('textarea')].some(e => e.offsetWidth && !e.disabled))), 6000, 'composer');
    } catch (error) {
      console.error(await evaluate(() => document.body.innerText.slice(0, 400)));
      throw error;
    }
    summary.composerMs = elapsed();
    } else {
      summary.processOnly = true;
    }
    const state = read(loc('.gold-band', 'state.json'));
    assert.deepEqual(state.conversationWorkspaces.map(s => s.projectId), [projectId]);
    const previous = read(loc('previous-requests'));
    const waitForStartup = () => waitFor(() => startupRequests() >= previous + configured,
      60000, 'startup request completion');
    if (!skills) {
      if (missing || build === 'baseline') {
        const prior = read(loc('previous-probes'));
        await waitFor(() => probesStarted() > prior, 30000, 'diagnostic dispatch');
        summary.atDispatchMs = elapsed();
        await waitFor(() => markers('.blocked').length, 5000, 'blocked synthetic Agent');
        summary.atBarrierMs = elapsed();
      }
      summary.blocked = markers('.blocked').length;
      fs.unlinkSync(loc('hold'));
      if (build === 'baseline') {
        await waitFor(() => fs.existsSync(health) && Object.keys(read(health)).length === configured, 60000, 'persisted health');
        await waitFor(() => cycles() > read(loc('previous-cycles')),
          60000, 'one maintenance cycle');
      } else {
        await waitForStartup();
        const completions = startupCompletions().slice(previous);
        summary.completed = completions.length;
        assert.equal(summary.completed, configured);
        // The UI sends startup probes only after bootstrap and the initial
        // registry have arrived. Polling and enum dispatch occur later still.
        const starts = completions.map(line => {
          const end = Date.parse(line.split(' ')[0]);
          const ms = Number(line.match(/elapsed_ms=(\d+)/)?.[1]);
          return end - ms - Number(input);
        });
        assert(starts.every(ms => Number.isFinite(ms) && ms >= 0 && ms <= elapsed()));
        summary.summaryReceivedByMs = Math.min(...starts);
        summary.skipped = completions.filter(line => line.includes('skipped=true')).length;
        summary.failed = completions.filter(line => line.includes('failed=true')).length;
        summary.cancelled = completions.filter(line => line.includes('cancelled=true')).length;
        assert.equal(summary.failed, 0);
        assert.equal(summary.cancelled, 0);
        assert.equal(summary.skipped, configured - missing);
        // An observed terminal result must include its durable publication.
        assert.equal(Object.keys(read(health)).length, configured);
      }
      const unavailable = Object.entries(read(health)).filter(([,v]) => !v.available || !v.config_fingerprint);
      assert.deepEqual(unavailable.map(([id,v]) => [id, v.error?.code]), []);
      const starts = markers('.start').map(name => fs.readFileSync(path.join(events, name), 'utf8').trim().split(' '));
      summary.launches = starts.length;
      summary.peakHeld = Math.max(0, ...starts.map(pair => Number(pair[1])));
      summary.totalMs = elapsed();
      console.log(JSON.stringify(summary));
      if (build === 'candidate') {
        assert.equal(starts.length, missing);
        assert.equal(new Set(starts.map(pair => pair[0])).size, missing);
        assert(summary.peakHeld <= 4);
      }
    } else {
      if (build === 'candidate') await waitForStartup();
      if (label === 'review') await review(evaluate);
      else await measureMenu(evaluate);
    }
  } finally {
    close();
  }
}

if (action === 'prepare') prepare();
else if (action === 'measure' || action === 'process') await measure();
else throw new Error('Unknown test action');
