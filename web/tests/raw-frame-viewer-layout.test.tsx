/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { RawFrameViewer } from '@/components/acp/ACPChatDialog';
import { ConversationRunWorkspaceResourcePanel } from '@/components/workspace/ConversationRunWorkspaceResourcePanel';
import { getAcpRawFrames } from '@/api';
import i18n from '@/i18n';
import type { AcpRawFramePageVm, ConversationRunVm } from '@/types';

const maintenance = vi.hoisted(() => ({
  inspectAcpLogDamage: vi.fn(),
  repairAcpLogTail: vi.fn(),
  reenterAcpSession: vi.fn(),
  getAcpSession: vi.fn(),
}));

vi.mock('@/api', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/api')>(),
  getAcpRawFrames: vi.fn(),
  ...maintenance,
}));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const page: AcpRawFramePageVm = {
  items: Array.from({ length: 100 }, (_, index) => ({
    id: `frame-${index}`, lineNumber: index + 1, kind: 'notification',
    direction: 'inbound', content: JSON.stringify({ message: `Frame ${index}` }),
    contentTruncated: false,
  })),
  page: 0, pageSize: 100, total: 200, hasPrevious: false, hasNext: true, order: 'desc',
};

afterEach(() => { vi.clearAllMocks(); document.body.replaceChildren(); });

describe('raw frame viewport', () => {
  it('ignores late Raw reads from another project and never assigns a root repair to a child', async () => {
    let finish!: (page: AcpRawFramePageVm) => void;
    vi.mocked(getAcpRawFrames).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }))
      .mockResolvedValueOnce({ ...page, items: [{ ...page.items[0], content: 'New raw frame' }] });
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const render = (projectId: string, branchId: string) => <ConversationRunWorkspaceResourcePanel
      resource={{ kind: 'raw-frames', key: projectId, scopeKey: 'test', title: 'Raw frames', attention: false,
        locator: { projectId, taskId: 'task', runId: 'run', roundId: 'round', nodeId: 'node', attemptId: 'attempt', branchId } }}
      run={{} as ConversationRunVm} agentRegistry={null} />;
    try {
      await act(async () => root.render(render('first-project', 'root')));
      await act(async () => root.render(render('second-project', 'child')));
      expect(container.textContent).toContain('New raw frame');
      await act(async () => finish({ ...page, items: [{ ...page.items[0], content: 'Old raw frame' }] }));
      expect(container.textContent).toContain('New raw frame');
      expect(container.textContent).not.toContain('Old raw frame');
      expect(container.querySelector('[data-acp-inspect="raw"]')).toBeNull();
    } finally { await act(async () => root.unmount()); }
  });

  it('refreshes Raw with the latest filter when a repair finishes during a search', async () => {
    let finishSearch!: (value: AcpRawFramePageVm) => void;
    let finishRepair!: (result: unknown) => void;
    vi.mocked(getAcpRawFrames).mockResolvedValueOnce(page)
      .mockReturnValueOnce(new Promise(resolve => { finishSearch = resolve; }))
      .mockResolvedValueOnce({ ...page, search: 'verified', items: [{ ...page.items[0], content: 'New match' }] });
    maintenance.inspectAcpLogDamage.mockResolvedValueOnce({
      kind: 'raw', retainedRecords: 100, damageOffset: 321, damageBytes: 12, latestSeq: null,
      canRepair: true, token: 'raw-token', historyOnly: false,
    });
    maintenance.repairAcpLogTail.mockReturnValueOnce(new Promise(resolve => { finishRepair = resolve; }));
    const locator = { projectId: 'project', taskId: 'task', runId: 'run', roundId: 'round',
      nodeId: 'node', attemptId: 'attempt', branchId: 'root' };
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => root.render(
        <ConversationRunWorkspaceResourcePanel
          resource={{ kind: 'raw-frames', key: 'raw-test', scopeKey: 'test', title: 'Raw frames', attention: false, locator }}
          run={{} as ConversationRunVm} agentRegistry={null} />,
      ));
      await act(async () => container.querySelector<HTMLButtonElement>('[data-acp-inspect="raw"]')!.click());
      await act(async () => document.querySelector<HTMLButtonElement>('[data-acp-repair="raw"]')!.click());
      const search = container.querySelector<HTMLInputElement>('[data-raw-frame-toolbar] input')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, 'verified');
        search.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => search.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'Enter' })));
      expect(vi.mocked(getAcpRawFrames).mock.calls[1][6]).toMatchObject({ search: 'verified' });
      await act(async () => finishRepair({ state: 'repaired', historyOnly: false }));
      expect(vi.mocked(getAcpRawFrames).mock.calls[2][6]).toMatchObject({ page: 0, search: 'verified' });
      await act(async () => finishSearch({ ...page, items: [{ ...page.items[0], content: 'Stale match' }] }));
      expect(container.textContent).toContain('New match');
      expect(container.textContent).not.toContain('Stale match');
    } finally { await act(async () => root.unmount()); }
  });

  it.each([
    { changed: false, maintenancePending: false, rawChanged: false, rawMaintenancePending: false },
    { changed: false, maintenancePending: true, warning: 'acp.log-invalid-evidence', rawChanged: true, rawMaintenancePending: false },
    { changed: false, maintenancePending: false, rawChanged: false, rawMaintenancePending: true },
    { changed: true, maintenancePending: false, rawChanged: false, rawMaintenancePending: true, rawWarning: 'acp.log-io-failed' },
  ])('rechecks a pending publication for Raw only on explicit retry %o', async outcome => {
    vi.mocked(getAcpRawFrames).mockRejectedValueOnce(new Error('unreadable frame')).mockResolvedValue(page);
    maintenance.inspectAcpLogDamage.mockRejectedValueOnce({ code: 'acp.log-maintenance-pending', params: {} });
    maintenance.reenterAcpSession.mockResolvedValueOnce(outcome);
    const locator = { projectId: 'project', taskId: 'task', runId: 'run', roundId: 'round',
      nodeId: 'node', attemptId: 'attempt', branchId: 'root' };
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => root.render(
        <ConversationRunWorkspaceResourcePanel
          resource={{ kind: 'raw-frames', key: 'raw-test', scopeKey: 'test', title: 'Raw frames', attention: false, locator }}
          run={{} as ConversationRunVm} agentRegistry={null} />,
      ));
      await act(async () => container.querySelector<HTMLButtonElement>('[data-acp-inspect="raw"]')!.click());
      expect(maintenance.reenterAcpSession).not.toHaveBeenCalled();
      const retry = container.querySelector<HTMLButtonElement>('[data-acp-reentry-retry]');
      expect(retry).not.toBeNull();
      await act(async () => retry!.click());
      expect(maintenance.reenterAcpSession).toHaveBeenCalledExactlyOnceWith(locator);
      expect(maintenance.repairAcpLogTail).not.toHaveBeenCalled();
      expect(maintenance.getAcpSession).not.toHaveBeenCalled();
      if (outcome.rawMaintenancePending) {
        expect(getAcpRawFrames).toHaveBeenCalledOnce();
        expect(container.querySelector('[data-acp-reentry-retry]')).not.toBeNull();
        expect(container.querySelector('[data-acp-maintenance-error]')).not.toBeNull();
        return;
      }
      expect(getAcpRawFrames).toHaveBeenCalledTimes(2);
      expect(container.querySelector('[data-acp-reentry-retry]')).toBeNull();
    } finally { await act(async () => root.unmount()); }
  });

  it('keeps Raw maintenance explicit and independent of Timeline even when the frame page fails', async () => {
    vi.mocked(getAcpRawFrames).mockRejectedValueOnce(new Error('unreadable frame')).mockResolvedValue(page);
    maintenance.inspectAcpLogDamage.mockResolvedValue({
      kind: 'raw', retainedRecords: 100, damageOffset: 321, damageBytes: 12, latestSeq: null,
      canRepair: true, token: 'raw-token', historyOnly: false,
    });
    maintenance.repairAcpLogTail.mockResolvedValue({ state: 'repaired', historyOnly: false });
    const locator = {
      projectId: 'project', taskId: 'task', runId: 'run', roundId: 'round', nodeId: 'node',
      attemptId: 'attempt', branchId: 'root', outerNodeId: 'parent', outerAttemptId: 'parent-attempt',
    };
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => root.render(
        <ConversationRunWorkspaceResourcePanel
          resource={{ kind: 'raw-frames', key: 'raw-test', scopeKey: 'test', title: 'Raw frames', attention: false, locator }}
          run={{} as ConversationRunVm} agentRegistry={null} />,
      ));
      expect(container.textContent).toContain('unreadable frame');
      expect(maintenance.inspectAcpLogDamage).not.toHaveBeenCalled();
      const inspect = container.querySelector<HTMLButtonElement>('[data-acp-inspect="raw"]');
      expect(inspect).not.toBeNull();
      await act(async () => inspect!.click());
      expect(maintenance.inspectAcpLogDamage).toHaveBeenCalledWith(expect.objectContaining({
        ...locator, branchId: 'root', kind: 'raw', requestId: expect.any(String),
      }));
      expect(maintenance.repairAcpLogTail).not.toHaveBeenCalled();
      expect(document.querySelector('[data-acp-repair="timeline"]')).toBeNull();
      await act(async () => document.querySelector<HTMLButtonElement>('[data-acp-repair="raw"]')!.click());
      expect(maintenance.repairAcpLogTail).toHaveBeenCalledWith(expect.objectContaining({
        ...locator, branchId: 'root', kind: 'raw', token: 'raw-token',
      }));
      expect(maintenance.getAcpSession).not.toHaveBeenCalled();
      expect(getAcpRawFrames).toHaveBeenCalledTimes(2);
      expect(container.querySelectorAll('[data-raw-frame-scroll-area] details')).toHaveLength(100);
    } finally { await act(async () => root.unmount()); }
  });

  it('keeps query controls outside the only scrollable frame list and preserves query actions', async () => {
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    const onQueryChange = vi.fn();
    try {
      await act(async () => root.render(
        <RawFrameViewer page={page} query={{ page: 0, pageSize: 100, order: 'desc', search: 'Frame' }}
          loading={false} onQueryChange={onQueryChange} />,
      ));
      const list = container.querySelector('[data-raw-frame-scroll-area]');
      expect(list, 'frame rows need their own scroll viewport').not.toBeNull();
      expect(list?.classList.contains('overflow-y-auto')).toBe(true);
      expect(list?.classList.contains('min-h-0')).toBe(true);
      expect(list?.querySelectorAll('details')).toHaveLength(100);
      expect(list?.querySelector('input, button, [role="combobox"]')).toBeNull();
      const viewer = list!.parentElement!;
      expect(viewer.classList.contains('flex-col')).toBe(true);
      expect(viewer.classList.contains('overflow-hidden')).toBe(true);
      const toolbar = container.querySelector('[data-raw-frame-toolbar]')!;
      expect(toolbar.parentElement).toBe(viewer);
      expect(toolbar.classList.contains('shrink-0')).toBe(true);
      const click = async (key: string) => {
        const button = Array.from(toolbar.querySelectorAll('button')).find((node) => node.textContent === i18n.t(key));
        expect(button).toBeDefined();
        await act(async () => button!.click());
      };
      await click('acp.rawOlder');
      expect(onQueryChange).toHaveBeenLastCalledWith({ page: 1, pageSize: 100, order: 'desc', search: 'Frame' });
      await click('acp.rawSearch');
      expect(onQueryChange).toHaveBeenLastCalledWith({ page: 0, pageSize: 100, order: 'desc', search: 'Frame' });
    } finally { await act(async () => root.unmount()); }
  });

  it('constrains the workspace host instead of scrolling the toolbar with the resource', async () => {
    vi.mocked(getAcpRawFrames).mockResolvedValue(page);
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => root.render(
        <ConversationRunWorkspaceResourcePanel
          resource={{ kind: 'raw-frames', key: 'raw-test', scopeKey: 'test', title: 'Raw frames',
            locator: { projectId: 'project', taskId: 'task', runId: 'run', roundId: 'round', nodeId: 'node', attemptId: 'attempt' } }}
          run={{} as ConversationRunVm} agentRegistry={null} />,
      ));
      const host = container.querySelector('[data-right-workspace-resource="raw-frames"]')!;
      expect(host.classList.contains('overflow-y-auto')).toBe(false);
      expect(host.classList.contains('overflow-hidden')).toBe(true);
      expect(host.classList.contains('flex-col')).toBe(true);
      expect(host.querySelectorAll('[data-raw-frame-scroll-area]')).toHaveLength(1);
      expect(getAcpRawFrames).toHaveBeenCalledTimes(1);
    } finally { await act(async () => root.unmount()); }
  });
});
