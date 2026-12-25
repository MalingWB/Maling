import { execFileSync } from 'node:child_process';
import { readFileSync, statSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { readChannelConfig } from './channel-config.mjs';

export function findDomainReferences(files, references) {
  const needles = references.map((value) => Buffer.from(value).toString('latin1').toLowerCase());
  const matches = [];
  for (const { path, content } of files) {
    const text = content.toString('latin1').toLowerCase();
    if (needles.some((needle) => text.includes(needle))) matches.push(path);
  }
  return matches;
}

function* trackedFiles(root) {
  const paths = execFileSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard'], { cwd: root })
    .toString('utf8').split('\0').filter(Boolean);
  for (const path of new Set(paths)) {
    try {
      const absolute = resolve(root, path);
      if (statSync(absolute).isFile()) yield { path, content: readFileSync(absolute) };
    } catch (error) {
      if (error.code !== 'ENOENT') throw error; // A tracked file may have been deleted in the working tree.
    }
  }
}

export function scanTrackedFiles(root, references) {
  return findDomainReferences(trackedFiles(root), references);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const config = readChannelConfig('wb');
    // Other documents can share this host. Only the configured guide link is private.
    const matches = scanTrackedFiles(process.cwd(), [
      new URL(config.metricsBaseUrl).hostname,
      new URL(config.multicaBaseUrl).hostname,
      config.onboardingGuideUrl,
    ]);
    if (matches.length) throw new Error(`WB service domain or onboarding guide URL is present in repository files:\n${matches.join('\n')}`);
    console.log('WB service domains and onboarding guide URL are absent from repository files.');
  } catch (error) {
    console.error(error.message || 'Invalid WB service origin.');
    process.exitCode = 1;
  }
}
