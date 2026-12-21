/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import '@/i18n';

import type { AttachmentItem } from '@/lib/attachment-service';
import { TooltipProvider } from '@/components/ui/tooltip';

const imageActionMocks = vi.hoisted(() => ({
  copy: vi.fn(() => Promise.resolve()),
  save: vi.fn(() => Promise.resolve(true)),
}));

vi.mock('@/lib/image-actions', () => ({
  copyImageAsset: imageActionMocks.copy,
  IMAGE_ACTION_FEEDBACK_DURATION_MS: 1_800,
  saveImageAssetAs: imageActionMocks.save,
}));

import { ComposerContextArea } from '@/components/shared/ComposerContextArea';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

class PassiveResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

const imageAttachment: AttachmentItem = {
  id: 'image',
  name: 'shot.png',
  size: 4,
  mime: 'image/png',
  file: new File([new Uint8Array([1, 2, 3, 4])], 'shot.png', { type: 'image/png' }),
  previewUrl: 'blob:shot',
  source: 'paste',
};

async function openContextMenu(target: Element) {
  await act(async () => {
    target.dispatchEvent(new MouseEvent('contextmenu', {
      bubbles: true,
      cancelable: true,
      button: 2,
      buttons: 2,
      clientX: 12,
      clientY: 12,
    }));
  });
}

describe('composer image attachment context menu', () => {
  beforeEach(() => {
    vi.stubGlobal('ResizeObserver', PassiveResizeObserver);
    imageActionMocks.copy.mockClear();
    imageActionMocks.save.mockClear();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    document.body.replaceChildren();
  });

  it('offers the shared image actions from an image thumbnail', async () => {
    vi.useFakeTimers();
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <ComposerContextArea
              attachments={[imageAttachment]}
              onRemoveAttachment={vi.fn()}
              onPreviewAttachment={vi.fn()}
            />
          </TooltipProvider>,
        );
      });

      const thumbnail = container.querySelector('img');
      expect(thumbnail).not.toBeNull();
      await openContextMenu(thumbnail!);

      const menu = document.querySelector('[data-slot="context-menu-content"]');
      expect(menu?.textContent).toContain('复制图片');
      expect(menu?.textContent).toContain('图片另存为');

      const copyItem = Array.from(document.querySelectorAll<HTMLElement>('[data-slot="context-menu-item"]'))
        .find((item) => item.textContent?.includes('复制图片'));
      await act(async () => copyItem?.click());

      expect(imageActionMocks.copy).toHaveBeenCalledOnce();
      expect(imageActionMocks.copy).toHaveBeenCalledWith(imageAttachment);
      expect(document.body.textContent).toContain('图片已复制');

      await act(async () => vi.advanceTimersByTime(1_800));
      expect(document.body.textContent).not.toContain('图片已复制');
    } finally {
      await act(async () => root.unmount());
    }
  });

  it('disables preview and open actions for unavailable restored references', async () => {
    const onPreviewAttachment = vi.fn();
    const onOpenWorkspaceFile = vi.fn();
    const container = document.body.appendChild(document.createElement('div'));
    const root = createRoot(container);
    try {
      await act(async () => root.render(<TooltipProvider><ComposerContextArea
        attachments={[{ id: 'missing', name: 'missing.png', size: 0, mime: 'image/png', source: 'dialog', unavailable: true }]}
        workspaceFiles={[{
          id: 'missing-file', source: { kind: 'workspace', projectId: 'p', relativePath: 'src/missing.ts' },
          projectId: 'p', relativePath: 'src/missing.ts', name: 'missing.ts', byteLength: null,
          mimeType: 'text/plain', unavailable: true,
        }]}
        onOpenWorkspaceFile={onOpenWorkspaceFile} onRemoveAttachment={vi.fn()}
        onRemoveWorkspaceFile={vi.fn()} onPreviewAttachment={onPreviewAttachment}
      /></TooltipProvider>));
      const attachment = container.querySelector<HTMLButtonElement>('[data-composer-attachment-unavailable="true"]');
      const workspaceFile = container.querySelector<HTMLButtonElement>('[data-composer-workspace-file-unavailable="true"]');
      expect(attachment?.disabled).toBe(true);
      expect(workspaceFile?.disabled).toBe(true);
      attachment?.click();
      workspaceFile?.click();
      expect(onPreviewAttachment).not.toHaveBeenCalled();
      expect(onOpenWorkspaceFile).not.toHaveBeenCalled();
    } finally { await act(async () => root.unmount()); }
  });

  it('does not attach image actions to non-image attachments', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <TooltipProvider>
            <ComposerContextArea
              attachments={[{
                id: 'text',
                name: 'notes.txt',
                size: 4,
                mime: 'text/plain',
                source: 'dialog',
              }]}
              onRemoveAttachment={vi.fn()}
              onPreviewAttachment={vi.fn()}
            />
          </TooltipProvider>,
        );
      });

      const previewButton = container.querySelector('button[aria-label^="notes.txt"]');
      expect(previewButton).not.toBeNull();
      await openContextMenu(previewButton!);

      expect(document.querySelector('[data-slot="context-menu-content"]')).toBeNull();
      expect(imageActionMocks.copy).not.toHaveBeenCalled();
      expect(imageActionMocks.save).not.toHaveBeenCalled();
    } finally {
      await act(async () => root.unmount());
    }
  });
});
