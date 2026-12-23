/** @vitest-environment jsdom */
import React, { act, useCallback, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it, vi } from 'vitest';
import { Sheet, SheetContent, SheetTitle } from '@/components/ui/sheet';
import { useWorkspaceComposerFocus } from '@/components/workspace/workspace-composer-focus';

function Fixture({ scope, dialog }: { scope: string; dialog: boolean }) {
  const [open, setOpen] = useState(dialog);
  const sheet = useRef<HTMLDivElement>(null);
  const target = useRef<HTMLTextAreaElement>(null);
  const dismiss = useCallback(() => setOpen(false), []);
  const handoff = useWorkspaceComposerFocus(sheet, dismiss, scope);
  const answer = <button data-answer onClick={() => handoff.focus(target.current!)}>Custom answer</button>;
  return <><textarea key={scope} ref={target} defaultValue="Question\nMy answer: " />
    {!dialog && answer}
    <Sheet open={open} onOpenChange={setOpen}><SheetContent ref={sheet} onCloseAutoFocus={handoff.afterClose} onOpenAutoFocus={handoff.cancel}>
      <SheetTitle>Plan</SheetTitle>{answer}
    </SheetContent></Sheet></>;
}

describe('workspace composer focus handoff', () => {
  it('never redirects a pending Sheet close to the replacement conversation', async () => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<Fixture scope="old" dialog />));
      const previous = host.querySelector('textarea')!;
      await act(async () => {
        document.querySelector<HTMLButtonElement>('[data-answer]')!.click();
        root.render(<Fixture scope="new" dialog />);
      });
      expect(previous.isConnected).toBe(false);
      await vi.waitFor(() => expect(document.querySelector('[role="dialog"]')).toBeNull());
      expect(document.activeElement).not.toBe(host.querySelector('textarea'));
    } finally { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); }
  });

  it.each([false, true])('focuses the writable editor after a custom answer, compact=%s', async dialog => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(<Fixture scope="one" dialog={dialog} />));
      const editor = host.querySelector('textarea')!;
      await act(async () => document.querySelector<HTMLButtonElement>('[data-answer]')!.click());
      await vi.waitFor(() => expect(document.activeElement).toBe(editor));
      expect(document.querySelector('[role="dialog"]')).toBeNull();
      expect(editor.selectionStart).toBe(editor.value.length);
    } finally { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); }
  });
});
