import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { parse } from 'yaml';

const workflow = parse(readFileSync(new URL('../.github/workflows/pr-checks.yml', import.meta.url), 'utf8'));
const prOnly = "github.event_name == 'pull_request'";

function requiredCommand(job, command) {
  const index = job.steps.findIndex(step => step.run === command);
  assert.ok(index >= 0, 'missing step: ' + command);
  const step = job.steps[index];
  assert.ok(!step.if && !step['continue-on-error'], command);
  return index;
}

test('PR Web checks install the root and diagnostics dependencies before exercising all three suites', () => {
  const job = workflow.jobs.verify;
  assert.equal(job.if, prOnly);
  const setup = job.steps.findIndex(step => step.uses?.startsWith('actions/setup-node@') && Number(step.with['node-version']) === 22);
  const root = requiredCommand(job, 'npm ci');
  const capture = requiredCommand(job, 'npm ci --prefix scripts/diagnostics/claude-capture');
  assert.ok(setup >= 0 && setup < root && setup < capture);
  assert.ok(requiredCommand(job, 'npm run demo:typecheck') > root);
  assert.ok(requiredCommand(job, 'npm run test:scripts') > Math.max(root, capture));
  assert.ok(requiredCommand(job, 'npm run web:test') > root);
  assert.ok(requiredCommand(job, 'npm run web:build') > root);
});

test('PR Rust checks exercise formatting, the disallowed-methods lint and all workspace targets', () => {
  const job = workflow.jobs.verify;
  assert.equal(job.if, prOnly);
  requiredCommand(job, 'cargo fmt --all -- --check');
  requiredCommand(job, 'cargo clippy --workspace --all-targets -- -A clippy::all -D clippy::disallowed_methods');
  requiredCommand(job, 'cargo test --workspace --all-targets');
});

test('verify requires success from the PR verification steps', () => {
  const job = workflow.jobs.verify;
  assert.equal(job.if, prOnly);
  assert.ok(!job['continue-on-error']);
  assert.ok(job.steps.every(step => !step['continue-on-error']));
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
