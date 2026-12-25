/** @vitest-environment jsdom */
import { describe, expect, it } from 'vitest';
import { isCloseTabShortcut, targetOwnsCloseTabShortcut } from '@/lib/workspace-shortcuts';

const key = (overrides: Partial<KeyboardEvent>) => ({ key: 'w', metaKey: false, ctrlKey: true, shiftKey: false, altKey: false, ...overrides });

describe('workspace close-tab shortcut', () => {
  it('matches Cmd/Ctrl+W only', () => {
    expect(isCloseTabShortcut(key({}))).toBe(true);
    expect(isCloseTabShortcut(key({ ctrlKey: false, metaKey: true }))).toBe(true);
    expect(isCloseTabShortcut(key({ shiftKey: true }))).toBe(false);
    expect(isCloseTabShortcut(key({ altKey: true }))).toBe(false);
    expect(isCloseTabShortcut(key({ key: 't' }))).toBe(false);
    expect(isCloseTabShortcut(key({ ctrlKey: false }))).toBe(false);
  });

  it('lets text fields, the terminal and the in-app browser keep the keystroke, but not the file editor', () => {
    const element = (html: string) => {
      document.body.innerHTML = html;
      return document.querySelector('[data-target]')!;
    };
    expect(targetOwnsCloseTabShortcut(element('<textarea data-target></textarea>'))).toBe(true);
    expect(targetOwnsCloseTabShortcut(element('<input data-target />'))).toBe(true);
    expect(targetOwnsCloseTabShortcut(element('<div class="xterm"><div data-target></div></div>'))).toBe(true);
    expect(targetOwnsCloseTabShortcut(element('<div data-browser-viewport="true"><div data-target></div></div>'))).toBe(true);
    expect(targetOwnsCloseTabShortcut(element('<div contenteditable="true" data-target></div>'))).toBe(true);
    expect(targetOwnsCloseTabShortcut(element('<div class="cm-editor"><div class="cm-content" contenteditable="true" data-target></div></div>'))).toBe(false);
    expect(targetOwnsCloseTabShortcut(element('<div class="cm-editor"><textarea data-target></textarea></div>'))).toBe(false);
    expect(targetOwnsCloseTabShortcut(element('<button data-target></button>'))).toBe(false);
    expect(targetOwnsCloseTabShortcut(null)).toBe(false);
    document.body.replaceChildren();
  });
});
