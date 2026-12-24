import { describe, expect, it } from 'vitest';
import { forgeMemberPublications } from '@/lib/forge-publication';
import type { ForgeCompileOutcomeVm, ForgeSpecVm } from '@/types';

const spec: ForgeSpecVm = {
  specVersion: '0.1', revision: 3, intent: '',
  workflows: [{ id: 'a', name: 'A', stages: [] }],
};
const saved = { spec, templateIds: ['ta'], status: 'saved' } as Extract<ForgeCompileOutcomeVm, {status: 'saved'}>;

describe('member publication facts', () => {
  it('never assigns a previous save to a new workflow occupying its position', () => {
    const replacement = { ...spec, revision: 4, workflows: [{ id: 'b', name: 'B', stages: [] }], publications: { b: { state: 'unpublished' as const } } };
    expect(forgeMemberPublications(replacement, saved)).toEqual(replacement.publications);
  });
  it('uses a definition-only receipt only for the exact saved revision and member', () => {
    expect(forgeMemberPublications(spec, saved)).toEqual({ a: { state: 'published', templateId: 'ta' } });
    expect(forgeMemberPublications({ ...spec, revision: 4 }, saved)?.a?.state).not.toBe('published');
  });
});
