import { readFileSync } from 'node:fs';
import path from 'node:path';

import { describe, expect, it } from 'vitest';

describe('sheet close focus treatment', () => {
  it('shows a keyboard-only focus ring without styling every open sheet as selected', () => {
    const source = readFileSync(path.resolve(__dirname, '../src/components/ui/sheet.tsx'), 'utf8');
    const closeButton = source.match(/<SheetPrimitive\.Close className="([^"]+)"/)?.[1] ?? '';

    expect(closeButton).toContain('focus-visible:ring-2');
    expect(closeButton).not.toContain('focus:ring-2');
    expect(closeButton).not.toContain('data-[state=open]:bg-secondary');
  });

  it('prevents auto focus on the compact workspace sheets', () => {
    const source = readFileSync(path.resolve(__dirname, '../src/components/workspace/WorkspaceShell.tsx'), 'utf8');

    // The workspace entry compact sheet was replaced by the fixed icon rail;
    // the remaining embedded sheet is the narrow-window navigation drawer,
    // which keeps the same keyboard-only focus treatment.
    expect(source).toContain('onOpenAutoFocus={event => event.preventDefault()}');
    expect(source).not.toContain('autoFocus');
  });
});
