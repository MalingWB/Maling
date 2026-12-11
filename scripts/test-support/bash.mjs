import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import path from 'node:path';

export function resolveBash() {
  if (process.env.GOLD_BAND_TEST_BASH) return process.env.GOLD_BAND_TEST_BASH;
  if (process.platform !== 'win32') return 'bash';

  const whereGit = spawnSync('where.exe', ['git'], { encoding: 'utf8', windowsHide: true });
  const gitPath = whereGit.stdout?.split(/\r?\n/).find(Boolean);
  if (gitPath) {
    const candidate = path.join(path.dirname(path.dirname(gitPath)), 'bin', 'bash.exe');
    if (existsSync(candidate)) return candidate;
  }
  return 'bash';
}
