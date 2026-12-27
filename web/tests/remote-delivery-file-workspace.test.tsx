/** @vitest-environment jsdom */
import { useEffect, useState } from 'react';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as api from '@/api';
import i18n from '@/i18n';
import { RemoteDeliverySheet } from '@/components/conversation/RemoteDeliverySheet';
import { TooltipProvider } from '@/components/ui/tooltip';
import { ConversationAssetWorkspacePanel } from '@/components/workspace/files/ConversationAssetWorkspacePanel';
import {
  RightWorkspaceProvider, createConversationWorkspaceScope, remoteDeliveryFileWorkspaceResourceKey, useRightWorkspace,
} from '@/components/workspace/right-workspace-context';
import type { LocalDeliveryDraftVm } from '@/types';

vi.mock('@/api');
vi.mock('@/components/workspace/files/ReadonlyTextWorkspaceViewer', () => ({
  ReadonlyTextWorkspaceViewer: (props: { documentKey: string; name: string; value: string }) => (
    <div data-testid="readonly-text-workspace" data-name={props.name}>{props.value}</div>
  ),
}));
vi.mock('@/components/workspace/files/WorkspaceImageCanvas', () => ({ WorkspaceImageCanvas: () => <div data-testid="workspace-image" /> }));

const reads = vi.mocked(api);
const run = { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'run-1' };
const scope = createConversationWorkspaceScope(run);
const locator = { workspaceId: 'ws', bindingGeneration: 1, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'remote-1' };
const report = { field: 'report', name: 'report.md', bytes: 10, independent: false, markdownUrl: 'https://m.example/files/report' };
const evidence = { field: 'evidence', name: 'evidence.png', bytes: 2048, independent: false };
const fileKey = (field: string) => remoteDeliveryFileWorkspaceResourceKey({ locator, revision: 1, field });
const draft = (overrides: Partial<LocalDeliveryDraftVm> = {}): LocalDeliveryDraftVm => ({
  remoteTaskId: 'remote-1', revision: 3, missingResult: false, conclusion: 'pass', fields: [], attachments: [report, evidence], defects: [],
  bugIds: [], bugIdCount: 0, confirmed: false, submission: { state: 'none' }, created: [], writable: true, resubmittable: true, ...overrides,
});
const reportText = { title: 'report.md', kind: 'remote-delivery-file', content: '# Delivery report', metadata: { encoding: 'text', mimeType: 'text/markdown', size: 17 } };

/** The right workspace of a conversation page, rendering assets the way the shell registers them. */
function WorkspaceSurface() {
  const workspace = useRightWorkspace();
  useEffect(() => workspace.registerResourceRenderer('conversation-asset', (resource) => (
    resource.kind === 'conversation-asset' ? <ConversationAssetWorkspacePanel resource={resource} /> : null
  )), [workspace.registerResourceRenderer]);
  const active = workspace.tabs.find(tab => tab.key === workspace.activeTabKey) ?? null;
  return <div data-testid="surface">
    <output data-testid="tabs">{workspace.tabs.map(tab => tab.key).join('\n')}</output>
    {active ? workspace.renderResource(active) : null}
  </div>;
}

/** The conversation entry: the sheet closes when its caller is told to, and reopens when `epoch` changes. */
function Page({ entry, revision, epoch }: { entry: 'review' | 'edit'; revision: number; epoch: number }) {
  const [open, setOpen] = useState(true);
  useEffect(() => { setOpen(true); }, [epoch]);
  return <RightWorkspaceProvider scope={scope}>
    <TooltipProvider>
      <WorkspaceSurface />
      {open && <RemoteDeliverySheet locator={locator} revision={revision} stage={entry} onClose={() => setOpen(false)} />}
    </TooltipProvider>
  </RightWorkspaceProvider>;
}

let host: HTMLDivElement;
let root: Root;
const render = (entry: 'review' | 'edit' = 'review', revision = 3, epoch = 0) =>
  act(async () => { root.render(<Page entry={entry} revision={revision} epoch={epoch} />); });
const byId = (id: string) => {
  const el = document.querySelector<HTMLElement>(`[data-testid="${id}"]`);
  if (!el) throw new Error(`Missing ${id}`);
  return el;
};
const absent = (id: string) => document.querySelector(`[data-testid="${id}"]`) === null;
const click = (el: HTMLElement) => act(async () => el.click());
const typeInto = (el: HTMLElement, value: string) => act(async () => {
  const prototype = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
});

beforeEach(() => {
  vi.resetAllMocks();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
  reads.reviewLocalDelivery.mockResolvedValue(draft());
  reads.readLocalDeliveryFile.mockResolvedValue(reportText);
  reads.pickSaveDestination.mockResolvedValue('D:/out/report.md');
  reads.exportLocalDeliveryFile.mockResolvedValue(undefined);
  reads.openExternalUrl.mockResolvedValue(undefined);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

describe('delivery files at a conversation entry', () => {
  it('opens a file read-only in the right workspace and closes the sheet that covers it', async () => {
    await render();
    expect(byId('remote-delivery-sheet').textContent).toContain(i18n.t('remote.delivery.reviewTitle'));
    await click(byId('remote-delivery-file-report-preview'));
    // The sheet got out of the way; the file is the active tab of this conversation's workspace.
    expect(absent('remote-delivery-sheet')).toBe(true);
    expect(byId('tabs').textContent).toBe(fileKey('report'));
    expect(reads.readLocalDeliveryFile).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3, field: 'report' });
    expect(byId('readonly-text-workspace').textContent).toBe('# Delivery report');
    // Reviewing and previewing are reads only: nothing was written.
    expect(reads.reviewLocalDelivery).toHaveBeenCalledExactlyOnceWith({ locator, revision: 3 });
    expect(reads.exportLocalDeliveryFile).not.toHaveBeenCalled();
    expect(reads.saveLocalDelivery).not.toHaveBeenCalled();
    expect(reads.submitLocalDelivery).not.toHaveBeenCalled();
  });

  it('offers no preview in the edit layer: a file name is plain text that leaves the editor and its input alone', async () => {
    await render('edit');
    expect(byId('remote-delivery-sheet').textContent).toContain(i18n.t('remote.delivery.editTitle'));
    expect(absent('remote-delivery-file-report-preview')).toBe(true);
    expect(absent('remote-delivery-file-evidence-preview')).toBe(true);
    // Saving a copy does not leave the editor.
    expect(absent('remote-delivery-file-report-save')).toBe(false);
    await typeInto(byId('remote-delivery-note'), 'Typed note');
    const name = [...document.querySelectorAll<HTMLElement>('[data-testid="remote-delivery-sheet"] span')]
      .find(node => node.textContent === report.name)!;
    await click(name);
    // Nothing is read or opened, and the sheet keeps what was typed.
    expect(absent('remote-delivery-sheet')).toBe(false);
    expect(reads.readLocalDeliveryFile).not.toHaveBeenCalled();
    expect(byId('tabs').textContent).toBe('');
    expect((byId('remote-delivery-note') as HTMLTextAreaElement).value).toBe('Typed note');
    expect(reads.saveLocalDelivery).not.toHaveBeenCalled();
  });

  it('keeps one tab per file: files are told apart by field, and a newer revision replaces the tab', async () => {
    reads.reviewLocalDelivery.mockResolvedValueOnce(draft({ attachments: [report] }));
    await render();
    await click(byId('remote-delivery-file-report-preview'));
    expect(byId('tabs').textContent).toBe(fileKey('report'));

    reads.reviewLocalDelivery.mockResolvedValueOnce(draft({ revision: 4, attachments: [evidence] }));
    await render('review', 4, 1);
    await click(byId('remote-delivery-file-evidence-preview'));
    expect(byId('tabs').textContent).toBe(`${fileKey('report')}\n${fileKey('evidence')}`);
    expect(reads.readLocalDeliveryFile).toHaveBeenLastCalledWith({ locator, revision: 4, field: 'evidence' });

    reads.reviewLocalDelivery.mockResolvedValueOnce(draft({ revision: 5, attachments: [report] }));
    await render('review', 5, 2);
    await click(byId('remote-delivery-file-report-preview'));
    expect(byId('tabs').textContent).toBe(`${fileKey('report')}\n${fileKey('evidence')}`);
    expect(reads.readLocalDeliveryFile).toHaveBeenLastCalledWith({ locator, revision: 5, field: 'report' });
  });

  it('offers neither preview nor save once the submission was accepted and only the remote link remains', async () => {
    reads.reviewLocalDelivery.mockResolvedValueOnce(draft({ resubmittable: false, submission: { state: 'accepted' } }));
    await render();
    expect(absent('remote-delivery-sheet')).toBe(false);
    expect(absent('remote-delivery-file-report-preview')).toBe(true);
    expect(absent('remote-delivery-file-evidence-preview')).toBe(true);
    expect(absent('remote-delivery-file-report-save')).toBe(true);
    await click(byId('remote-delivery-file-report-remote'));
    expect(reads.openExternalUrl).toHaveBeenCalledExactlyOnceWith(report.markdownUrl);
    expect(reads.readLocalDeliveryFile).not.toHaveBeenCalled();
    expect(reads.pickSaveDestination).not.toHaveBeenCalled();
  });
});
