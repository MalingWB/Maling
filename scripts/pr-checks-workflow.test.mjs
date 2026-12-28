import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { parse } from 'yaml';
import { resolveBash } from './test-support/bash.mjs';

const workflow = parse(readFileSync(new URL('../.github/workflows/pr-checks.yml', import.meta.url), 'utf8'));
const prOnly = "github.event_name == 'pull_request'";

function requiredCommand(job, command) {
  assert.ok(!job['continue-on-error'], command);
  const matches = job.steps.filter(step => step.run === command);
  assert.equal(matches.length, 1, 'expected one step: ' + command);
  const [step] = matches;
  assert.ok(!step.if && !step['continue-on-error'], command);
  return job.steps.indexOf(step);
}

test('PR Web checks install only the root dependencies before exercising all three suites', () => {
  const job = workflow.jobs['verify-web'];
  assert.ok(job, 'missing verify-web job');
  assert.equal(job.if, prOnly);
  assert.equal(job.needs, undefined);
  const setup = job.steps.findIndex(step => step.uses?.startsWith('actions/setup-node@') && Number(step.with['node-version']) === 22);
  const root = requiredCommand(job, 'npm ci');
  assert.ok(setup >= 0 && setup < root);
  const installs = job.steps.filter(step => /\bnpm\s+(?:ci|install)\b/u.test(step.run));
  assert.deepEqual(installs.map(step => step.run), ['npm ci']);
  assert.ok(requiredCommand(job, 'npm run demo:typecheck') > root);
  const rust = job.steps.findIndex(step => step.uses === 'dtolnay/rust-toolchain@stable' && !step.if && !step['continue-on-error']);
  const scripts = requiredCommand(job, 'npm run test:scripts');
  const directCargo = requiredCommand(job, "sed -i '/^replace-with = \"rsproxy-sparse\"/d' .cargo/config.toml");
  assert.ok(rust < directCargo && directCargo < scripts, 'use crates.io before the Agent Catalog build gate');
  assert.ok(scripts > root && rust >= 0 && rust < scripts, 'the Agent Catalog build gate needs Cargo');
  assert.ok(requiredCommand(job, 'npm run web:test') > root);
  assert.ok(requiredCommand(job, 'npm run web:build') > root);
});

test('root test dependencies match the capture wrapper parser without installing the Claude adapter', () => {
  const root = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
  const capture = JSON.parse(readFileSync(new URL('./diagnostics/claude-capture/package.json', import.meta.url), 'utf8'));
  assert.equal(root.devDependencies.split2, capture.dependencies.split2);
  assert.equal(root.devDependencies['@agentclientprotocol/claude-agent-acp'], undefined);
  assert.equal(root.dependencies['@agentclientprotocol/claude-agent-acp'], undefined);
});

test('PR Rust checks exercise formatting, the disallowed-methods lint and all workspace targets', () => {
  const job = workflow.jobs['verify-rust'];
  assert.ok(job, 'missing verify-rust job');
  assert.equal(job.if, prOnly);
  assert.equal(job.needs, undefined);
  requiredCommand(job, 'cargo fmt --all -- --check');
  requiredCommand(job, 'cargo clippy --workspace --all-targets -- -A clippy::all -D clippy::disallowed_methods');
  requiredCommand(job, 'cargo test --workspace --all-targets --no-fail-fast');
});

test('verify requires success from the PR verification steps', t => {
  const job = workflow.jobs.verify;
  assert.equal(job.name, 'verify');
  assert.equal(job.if, 'always() && ' + prOnly);
  assert.deepEqual(job.needs.toSorted(), ['verify-rust', 'verify-web']);
  assert.ok(!job['continue-on-error']);
  const step = job.steps.find(step => step.shell === 'bash');
  assert.ok(step && !step.if && !step['continue-on-error']);
  const env = { ...workflow.env, ...job.env, ...step.env };
  assert.equal(env.RUST_RESULT, '${{ needs.verify-rust.result }}');
  assert.equal(env.WEB_RESULT, '${{ needs.verify-web.result }}');

  const script = [
    'check_result() {', step.run, '}',
    'for RUST_RESULT in success failure skipped cancelled; do',
    '  for WEB_RESULT in success failure skipped cancelled; do',
    '    if check_result; then echo "$RUST_RESULT $WEB_RESULT"; fi',
    '  done',
    'done',
  ].join('\n');
  const bash = resolveBash();
  if (process.platform === 'win32' && spawnSync(bash, ['--version'], { windowsHide: true }).status !== 0) {
    t.skip('Git Bash is unavailable on this Windows installation');
    return;
  }
  const result = spawnSync(bash, ['-s'], { input: script, encoding: 'utf8', windowsHide: true });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout.trim(), 'success success');
});

test('macOS independently checks the desktop crate and trash round trip on PRs and manual dispatch', () => {
  assert.deepEqual(Object.keys(workflow.on).sort(), ['pull_request', 'workflow_dispatch']);
  const job = workflow.jobs['macos-rust'];
  assert.equal(job.name, 'Check macOS Rust');
  assert.equal(job.if, undefined);
  assert.equal(job.needs, undefined);
  requiredCommand(job, 'cargo check -p gold-band-desktop --all-targets');
  requiredCommand(job, 'cargo test -p gold-band-desktop --bin gold-band-desktop workspace_files::trash_bin -- --include-ignored');
});
