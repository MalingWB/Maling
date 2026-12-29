import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';

const scriptsDir = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(scriptsDir, '..');
const releaseBranches = ['main', 'main_1.0.0'];
const branchGuard = releaseBranches.map((branch) => `github.ref == 'refs/heads/${branch}'`).join(' || ');

async function readWorkflow(file) {
  return parse(await readFile(path.join(repoRoot, '.github/workflows', file), 'utf8'));
}

for (const [file, jobId, buildCommand] of [
  ['release-please.yml', 'build', 'tauri-apps/tauri-action@v0'],
  ['release.yml', 'build', 'tauri-apps/tauri-action@v0'],
  ['macos-intel-devtools.yml', 'build', 'npm run build -- --devtools'],
  ['pr-checks.yml', 'verify-web', 'npm run web:build'],
]) {
  test(`${file} gives the production web build 4096 MiB of Node old space`, async () => {
    const workflow = await readWorkflow(file);
    const job = workflow.jobs[jobId];
    const steps = job.steps.filter((step) => (step.uses ?? step.run) === buildCommand);
    assert.equal(steps.length, 1, `expected one ${buildCommand} step in ${jobId}`);
    const env = { ...workflow.env, ...job.env, ...steps[0].env };
    assert.equal(env.NODE_OPTIONS, '--max-old-space-size=4096');
  });
}

test('Release Please targets only the selected release branch on push or dispatch', async () => {
  const workflow = await readWorkflow('release-please.yml');
  assert.ok(Object.hasOwn(workflow.on, 'workflow_dispatch'));
  assert.deepEqual(workflow.on.push.branches, releaseBranches);
  const job = workflow.jobs['release-please'];
  assert.equal(job.if, branchGuard);
  const action = job.steps.find((step) => step.uses?.startsWith('googleapis/release-please-action@'));
  assert.equal(action.with['target-branch'], '${{ github.ref_name }}');
  assert.equal(action.with['skip-github-pull-request'],
    "${{ github.event_name == 'push' && contains(github.event.head_commit.message, format('release-please--branches--{0}--components--', github.ref_name)) }}");
});

test('manual releases validate the selected branch before Cargo and pin all checkouts', async () => {
  const { jobs } = await readWorkflow('release.yml');
  const preflight = jobs['release-preflight'];
  assert.equal(preflight.if, branchGuard);
  const [checkout, check] = preflight.steps;
  assert.ok(checkout.uses.startsWith('actions/checkout@'));
  assert.equal(checkout.with.ref, '${{ github.sha }}');
  assert.equal(checkout.with['fetch-depth'], 0);
  assert.equal(check.shell, 'bash');
  assert.equal(check.env.RELEASE_TAG, '${{ inputs.tag }}');
  assert.equal(preflight.outputs.sha, '${{ steps.' + check.id + '.outputs.sha }}');
  for (const job of [jobs.build, jobs['updater-json']]) {
    assert.ok([job.needs].flat().includes('release-preflight'));
    const checkouts = job.steps.filter((step) => step.uses?.startsWith('actions/checkout@'));
    assert.deepEqual(checkouts.map((step) => step.with.ref), [
      '${{ needs.release-preflight.outputs.sha }}', '${{ github.sha }}',
    ]);
    assert.equal(checkouts[1].with.path, 'release-tools');
  }
  assert.ok(jobs['updater-json'].needs.includes('build'));
});

test('manual preflight accepts ancestor tags only and checks out the exact tagged commit', async (t) => {
  const { jobs } = await readWorkflow('release.yml');
  const check = jobs['release-preflight'].steps.find((step) => step.id === 'release');
  assert.ok(check, 'missing release tag validation in preflight');
  const cwd = await mkdtemp(path.join(tmpdir(), 'release-preflight-'));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  const git = (...args) => execFileSync('git', ['-c', 'user.name=test', '-c', 'user.email=test@example.org',
    '-c', 'commit.gpgSign=false', '-c', 'tag.gpgSign=false', ...args], { cwd, encoding: 'utf8' }).trim();
  const bash = process.platform === 'win32' ? path.resolve(git('--exec-path'), '../../../bin/bash.exe') : 'bash';
  git('init', '-q', '-b', 'main');
  git('commit', '-q', '--allow-empty', '-m', 'base');
  const base = git('rev-parse', 'HEAD');
  git('tag', 'v0.22.0');
  git('switch', '-q', '-c', 'main_1.0.0');
  git('commit', '-q', '--allow-empty', '-m', 'release');
  const release = git('rev-parse', 'HEAD');
  git('tag', '-a', 'v0.23.0', '-m', 'release');
  git('branch', 'v0.24.0');
  git('commit', '-q', '--allow-empty', '-m', 'later');
  const tip = git('rev-parse', 'HEAD');
  const run = (tag, sha) => spawnSync(bash, ['-eo', 'pipefail', '-c', check.run], {
    cwd, encoding: 'utf8', env: { ...process.env, GITHUB_OUTPUT: 'outputs', GITHUB_SHA: sha, RELEASE_TAG: tag },
  });
  for (const tag of ['v0.23.0', 'v0.24.0', 'v0.22.0~0', 'main']) {
    assert.equal(run(tag, base).status, 1, tag);
  }
  assert.equal(git('rev-parse', 'HEAD'), tip);
  for (const [tag, sha, expected] of [['v0.23.0', tip, release], ['v0.22.0', base, base]]) {
    const result = run(tag, sha);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(git('rev-parse', 'HEAD'), expected);
  }
  assert.deepEqual((await readFile(path.join(cwd, 'outputs'), 'utf8')).trim().split(/\r?\n/),
    [`sha=${release}`, `sha=${base}`]);
});

test('release-please declares the pre-1.0 breaking-change policy', async () => {
  const rawConfig = await readFile(
    path.join(repoRoot, 'release-please-config.json'),
    'utf8',
  );
  const config = JSON.parse(rawConfig);

  assert.equal(config.packages?.['.']?.['bump-minor-pre-major'], true);
});

function assertWbEnv(workflow, job, step) {
  assert.ok(step, 'expected release step');
  const env = { ...workflow.env, ...job.env, ...step.env };
  assert.equal(env.GOLD_BAND_RELEASE_CHANNEL, 'wb');
  for (const key of ['GOLD_BAND_WB_BASE_URL', 'GOLD_BAND_WB_MULTICA_URL', 'GOLD_BAND_WB_ONBOARDING_GUIDE_URL']) {
    assert.equal(env[key], '${{ secrets.' + key + ' }}', step.name);
  }
}

for (const [file, toolingRoot] of [
  ['release-please.yml', ''],
  ['release.yml', 'release-tools/'],
]) {
  test(`${file} passes WB URLs to the release preflight Cargo check`, async () => {
    const workflow = await readWorkflow(file);
    const preflight = workflow.jobs['release-preflight'];
    const check = preflight.steps.find((step) => step.run === 'cargo check --workspace --all-targets');
    assert.ok(check, 'release preflight must check the Rust workspace');
    assertWbEnv(workflow, preflight, check);
  });

  test(`${file} builds signed WB packages for all four release platforms`, async () => {
    const workflow = await readWorkflow(file);
    assert.equal(workflow.env.GOLD_BAND_RELEASE_CHANNEL, 'wb');
    const build = workflow.jobs.build;
    assert.deepEqual(build.strategy.matrix.platform, [
      { name: 'windows-x64', runner: 'windows-latest' },
      { name: 'linux-x64', runner: 'ubuntu-22.04' },
      { name: 'macos-x64', runner: 'macos-15-intel' },
      { name: 'macos-arm64', runner: 'macos-15' },
    ]);
    assert.equal(build.env.TAURI_SIGNING_PRIVATE_KEY, '${{ secrets.WB_TAURI_SIGNING_PRIVATE_KEY }}');
    assert.equal(build.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD, '${{ secrets.WB_TAURI_SIGNING_PRIVATE_KEY_PASSWORD }}');
    assert.equal(build.env.GOLD_BAND_METRICS_API_KEY, '${{ secrets.GOLD_BAND_METRICS_API_KEY }}');
    const manifest = workflow.jobs['updater-json'];
    assertWbEnv(workflow, manifest, manifest.steps.find((step) => step.name === 'Generate localized updater manifests and release body'));
    assertWbEnv(workflow, build, build.steps.find((step) => step.run === `node ${toolingRoot}scripts/check-wb-domain.mjs`));

    const prepareIndex = build.steps.findIndex((step) => step.id === 'channel');
    assert.ok(prepareIndex >= 0, 'release credentials and channel config must be prepared before building');
    assert.equal(build.steps[prepareIndex].run,
      `node ${toolingRoot}scripts/prepare-release-build.mjs src-tauri/target/channel/tauri.release.conf.json`);
    const installIndex = build.steps.findIndex((step) => step.run === 'npm ci');
    assert.ok(installIndex > prepareIndex, 'missing credentials must fail before installing dependencies');
    const actionIndex = build.steps.findIndex((step) => step.uses?.startsWith('tauri-apps/tauri-action@'));
    assert.ok(actionIndex > prepareIndex);
    const action = build.steps[actionIndex];
    assertWbEnv(workflow, build, build.steps[prepareIndex]);
    assertWbEnv(workflow, build, action);
    assert.equal(action.with.args, '--config src-tauri/target/channel/tauri.release.conf.json');
    assert.equal(action.with.releaseName, '${{ steps.channel.outputs.release_name }}');
    assert.equal(action.with.releaseDraft, true);
    assert.equal(action.env?.GOLD_BAND_RELEASE_CHANNEL, undefined, 'the build must inherit the workflow channel');
    assert.equal(action.env?.TAURI_SIGNING_PRIVATE_KEY, undefined, 'the action must use the validated WB key');
  });
}
