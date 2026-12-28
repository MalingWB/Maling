/**
 * Documents above this size open on their source only: ProseMirror builds a node tree for the
 * whole document and the round-trip check parses it twice, which is fine for prose and not for
 * multi-megabyte generated files. The same ceiling orca uses for its rich mode.
 */
export const RICH_MARKDOWN_MAX_BYTES = 1024 * 1024;

/** UTF-8 byte size; the cheap upper bound settles oversized files without encoding them. */
export function utf8ByteLength(text: string): number {
  if (text.length > RICH_MARKDOWN_MAX_BYTES) return text.length * 3;
  return new TextEncoder().encode(text).length;
}
