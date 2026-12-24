import type { ForgeCompileOutcomeVm, ForgeMemberPublicationVm, ForgeSpecVm } from '../types';

/** A preview is authoritative. A definition-only save response proves only its own members at that revision. */
export function forgeMemberPublications(
  spec: ForgeSpecVm | null | undefined,
  saved: Extract<ForgeCompileOutcomeVm, { status: 'saved' }> | null | undefined,
): Record<string, ForgeMemberPublicationVm> | undefined {
  if (spec?.publications) return spec.publications;
  const receipt = saved?.spec;
  if (!spec || !receipt?.workflows || !saved || receipt.revision === undefined || receipt.revision !== spec.revision
    || receipt.workflows.length !== saved.templateIds.length) return undefined;
  return Object.fromEntries(receipt.workflows.flatMap(({ id }, index) => id && saved.templateIds[index]
    ? [[id, { state: 'published' as const, templateId: saved.templateIds[index] }]] : []));
}
