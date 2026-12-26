/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { RichMarkdownEditor } from '@/components/workspace/files/RichMarkdownEditor';
import { resetRemoteImageTrustForTests } from '@/lib/remote-image-trust-store';
import '@/i18n';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

beforeEach(() => {
  window.localStorage.clear();
  resetRemoteImageTrustForTests();
  // jsdom has no layout: ProseMirror's scroll-into-view reads range geometry that only exists in a browser.
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
  Element.prototype.scrollIntoView = () => undefined;
});
afterEach(() => {
  document.body.replaceChildren();
  vi.restoreAllMocks();
  resetRemoteImageTrustForTests();
});

async function until(condition: () => boolean, what: string, timeoutMs = 6_000) {
  const deadline = Date.now() + timeoutMs;
  while (!condition()) {
    if (Date.now() > deadline) throw new Error(`not reached: ${what}`);
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
  }
}

const DOCUMENT_WITH_LOCAL_AND_REMOTE = [
  '# Notes',
  '',
  '![diagram](docs/overview.png)',
  '',
  '![badge](https://cdn.example.invalid/shields/badge.svg)',
  '',
  'Body text.',
].join('\n');

describe('rich Markdown image loading policy', () => {
  it('renders only granted local images and keeps ungranted ones as placeholders without a raw src', async () => {
    const granted = vi.fn((src: string) => (src === 'docs/overview.png' ? 'http://gold-band-file.localhost/token-a' : null));
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    const onChange = vi.fn();
    try {
      await act(async () => root.render(
        <TooltipProvider>
          <RichMarkdownEditor value={DOCUMENT_WITH_LOCAL_AND_REMOTE} onChange={onChange} onSave={() => undefined}
            resolveImageSrc={granted} aria-label="workspace-file-editor" />
        </TooltipProvider>,
      ));
      // Wait for the editor surface.
      await until(() => !!host.querySelector('.gb-rich-markdown'), 'rich editor mounted');

      // The granted local image has a loadable src; it is the resolved URL, not the raw address.
      const loadedImages = host.querySelectorAll('[data-gb-rich-image="loaded"] img');
      expect(loadedImages).toHaveLength(1);
      expect(loadedImages[0]?.getAttribute('src')).toBe('http://gold-band-file.localhost/token-a');

      // The ungranted image is a placeholder: no img element, no src attribute anywhere.
      const placeholders = host.querySelectorAll('[data-gb-rich-image="placeholder"]');
      expect(placeholders).toHaveLength(1);
      expect(placeholders[0]?.textContent).toContain('badge');
      expect(host.querySelector('[data-gb-rich-image="placeholder"] img')).toBeNull();
      expect(host.querySelector('img[src="https://cdn.example.invalid/shields/badge.svg"]')).toBeNull();

      // The editor emits no markdown of its own: nothing changed the document.
      expect(onChange).not.toHaveBeenCalled();
    } finally {
      await act(async () => root.unmount());
      host.remove();
    }
  });

  it('keeps an unpermitted remote image out of the DOM and loads it once the resolver permits it', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    const refuse = () => null;
    try {
      await act(async () => root.render(
        <TooltipProvider>
          <RichMarkdownEditor value={DOCUMENT_WITH_LOCAL_AND_REMOTE} onChange={vi.fn()} onSave={() => undefined}
            resolveImageSrc={refuse} aria-label="workspace-file-editor" />
        </TooltipProvider>,
      ));
      await until(() => !!host.querySelector('.gb-rich-markdown'), 'editor mounted');
      // No permitted address yet: both images are placeholders, no img exists to fire a request.
      expect(host.querySelectorAll('[data-gb-rich-image="placeholder"]')).toHaveLength(2);
      // ProseMirror's own layout separator aside, no image carries a loadable src.
      expect(host.querySelector('img[src]')).toBeNull();

      // The host's resolver (driven by the trust store in the app) now permits the remote
      // address; the node view re-renders with a loadable src.
      const permit = (src: string) => (src.startsWith('https://') ? src : null);
      await act(async () => root.render(
        <TooltipProvider>
          <RichMarkdownEditor value={DOCUMENT_WITH_LOCAL_AND_REMOTE} onChange={vi.fn()} onSave={() => undefined}
            resolveImageSrc={permit} aria-label="workspace-file-editor" />
        </TooltipProvider>,
      ));
      await until(() => host.querySelectorAll('[data-gb-rich-image="loaded"] img').length === 1, 'permitted remote image loaded');
      const remote = host.querySelector<HTMLImageElement>('img[src="https://cdn.example.invalid/shields/badge.svg"]');
      expect(remote).not.toBeNull();
      expect(remote?.getAttribute('referrerpolicy')).toBe('no-referrer');
    } finally {
      await act(async () => root.unmount());
      host.remove();
    }
  });

  it('follows grant rotation purely in presentation: the img src changes without document transactions', async () => {
    let resolveCurrent: (src: string) => string | null = () => 'http://gold-band-file.localhost/token-1';
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    const onChange = vi.fn();
    try {
      await act(async () => root.render(
        <TooltipProvider>
          <RichMarkdownEditor value={'![diagram](docs/overview.png)'} onChange={onChange} onSave={() => undefined}
            resolveImageSrc={(src) => resolveCurrent(src)} aria-label="workspace-file-editor" />
        </TooltipProvider>,
      ));
      await until(() => host.querySelector('[data-gb-rich-image="loaded"] img')?.getAttribute('src') === 'http://gold-band-file.localhost/token-1', 'first token loaded');

      // The grant rotates: the same raw address now resolves to a fresh token.
      resolveCurrent = () => 'http://gold-band-file.localhost/token-2';
      await act(async () => root.render(
        <TooltipProvider>
          <RichMarkdownEditor value={'![diagram](docs/overview.png)'} onChange={onChange} onSave={() => undefined}
            resolveImageSrc={(src) => resolveCurrent(src)} aria-label="workspace-file-editor" />
        </TooltipProvider>,
      ));
      await until(() => host.querySelector('[data-gb-rich-image="loaded"] img')?.getAttribute('src') === 'http://gold-band-file.localhost/token-2', 'rotated token loaded');

      // Presentation-only: the document never changed, so the editor emitted no markdown update.
      expect(onChange).not.toHaveBeenCalled();
    } finally {
      await act(async () => root.unmount());
      host.remove();
    }
  });

  it('shows the not-available state when the permitted address fails to decode, and retries on resolution change', async () => {
    let resolveCurrent: (src: string) => string | null = () => 'http://gold-band-file.localhost/broken';
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    try {
      await act(async () => root.render(
        <TooltipProvider>
          <RichMarkdownEditor value={'![diagram](docs/overview.png)'} onChange={vi.fn()} onSave={() => undefined}
            resolveImageSrc={(src) => resolveCurrent(src)} aria-label="workspace-file-editor" />
        </TooltipProvider>,
      ));
      await until(() => !!host.querySelector('[data-gb-rich-image="loaded"] img'), 'image mounted');
      // jsdom does not load cross-origin images; simulate the decode failure.
      await act(async () => { host.querySelector('[data-gb-rich-image="loaded"] img')?.dispatchEvent(new Event('error')); });
      expect(host.querySelector('[data-gb-rich-image="placeholder"]')?.textContent).toContain('图片无法显示');

      // A re-issued grant resolves to a fresh address and the placeholder recovers.
      resolveCurrent = () => 'http://gold-band-file.localhost/reissued';
      await act(async () => root.render(
        <TooltipProvider>
          <RichMarkdownEditor value={'![diagram](docs/overview.png)'} onChange={vi.fn()} onSave={() => undefined}
            resolveImageSrc={(src) => resolveCurrent(src)} aria-label="workspace-file-editor" />
        </TooltipProvider>,
      ));
      await until(() => host.querySelector('[data-gb-rich-image="loaded"] img')?.getAttribute('src') === 'http://gold-band-file.localhost/reissued', 'reissued grant loaded');
    } finally {
      await act(async () => root.unmount());
      host.remove();
    }
  });
});
