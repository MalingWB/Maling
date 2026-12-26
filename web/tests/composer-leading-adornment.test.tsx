/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ComposerLeadingAdornment } from '@/components/conversation/ComposerLeadingAdornment';
import type { CommittedSlashItem } from '@/lib/slash-command';
import '@/i18n';

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const committedRole: CommittedSlashItem = {
  item: { kind: 'role', id: 'pf-dev', name: '开发', description: '开发角色', content: '完整角色定义' },
  prefix: '@开发',
  suffix: ' 修复登录超时',
};

describe('ComposerLeadingAdornment', () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      unobserve() {}
      disconnect() {}
    });
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  });

  async function renderAdornment(props: Partial<React.ComponentProps<typeof ComposerLeadingAdornment>> = {}) {
    await act(async () => root.render(
      <ComposerLeadingAdornment
        committedSlashCommand={null}
        forgeBinding={null}
        remoteTaskBinding={null}
        onUnbindRemoteTask={vi.fn()}
        adornmentRef={React.createRef<HTMLSpanElement>()}
        onUnbindForge={vi.fn()}
        {...props}
      />,
    ));
  }

  it('renders the committed role by itself', async () => {
    await renderAdornment({ committedSlashCommand: committedRole });

    expect(host.querySelector('[data-slot="slash-command-input-tag"]')).toBeTruthy();
    expect(host.textContent).toContain('开发');
  });

  it('renders no adornment slot at all when neither is active', async () => {
    await renderAdornment();

    expect(host.querySelector('span')).toBeNull();
  });

  it('shows the forge binding chip with an unbind control, coexisting with a committed role', async () => {
    const onUnbindForge = vi.fn();
    await renderAdornment({
      committedSlashCommand: committedRole,
      forgeBinding: { sourceTaskId: 'task-001', sourceProjectId: 'project-a', title: '源会话' },
      onUnbindForge,
    });

    expect(host.querySelector('[data-slot="slash-command-input-tag"]')).toBeTruthy();
    expect(host.textContent).toContain('生成 · 源会话');
    const unbindButton = host.querySelector<HTMLButtonElement>('button[aria-label="解除生成绑定"]');
    expect(unbindButton).toBeTruthy();
    await act(async () => unbindButton?.click());
    expect(onUnbindForge).toHaveBeenCalledTimes(1);
  });
});
