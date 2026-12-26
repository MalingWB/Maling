/** @vitest-environment jsdom */

import { act, useEffect, useState } from 'react';
import { ReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { ConversationComposer } from '@/components/conversation/ConversationComposer';
import { ConversationComposerDraftBoundary } from '@/components/conversation/ConversationComposerDraftBoundary';
import { useConversationComposerDraft } from '@/lib/conversation-composer-draft';
import { mockAgentRegistry } from '@/mockData';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ComposerContextArea } from '@/components/shared/ComposerContextArea';
import { TooltipProvider } from '@/components/ui/tooltip';

const materialize = vi.hoisted(() => vi.fn());
vi.mock('@/api', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/api')>(),
  materializeConversationAttachments: materialize,
  getAgentCommandCatalog: async (agentType: string, _path: string, projectId: string, includeSkills: boolean) => ({
    agentType, projectId, skillCommands: includeSkills ? [{ name: 'review', description: 'Local Skill' }] : [], acpCommands: [{ name: 'status', description: 'Show status' }],
  }),
}));

vi.mock('@/components/git/GitBranchSelector', () => ({ GitBranchSelector: () => null }));
vi.mock('@/components/workspace/workspace-file-reference-bridge', () => ({
  useWorkspaceFileReferenceBridge: () => ({ register: () => () => {} }),
  useWorkspaceFileReferenceCommands: () => null,
  useWorkspaceFileReferencePresentation: () => ({ isDocked: false }),
  useComposerQuoteCommand: () => null,
}));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

describe('composer attachments', () => {
  let container: HTMLDivElement;
  let root: Root;

  afterEach(async () => {
    await act(async () => root.unmount());
    document.body.replaceChildren();
    vi.unstubAllGlobals();
    materialize.mockReset();
  });

  function renderArea(props: Parameters<typeof ComposerContextArea>[0]) {
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    return act(async () => {
      root.render(
        <TooltipProvider>
          <ComposerContextArea {...props} />
        </TooltipProvider>,
      );
    });
  }

  it('excludes and restores one duplicate by ID without touching the local file or losing keyboard focus', async () => {
    const items = ['a', 'b'].map((id) => ({ id, filename: '同名.zip', contentType: null }));
    const setExcluded = vi.fn();
    const localRemove = vi.fn();
    const preview = vi.fn();
    function Area() {
      const [excludedIds, setIds] = useState<string[]>([]);
      return <ComposerContextArea
        attachments={[{ id: 'b', name: '同名.zip', mime: 'application/zip', size: 4, source: 'dialog' }]}
        onRemoveAttachment={localRemove} onPreviewAttachment={preview}
        remoteAttachments={{ items, excludedIds, onSetExcluded: (id, excluded) => {
          setExcluded(id, excluded);
          setIds(excluded ? [id] : []);
        } }}
      />;
    }
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () => root.render(<TooltipProvider><Area /></TooltipProvider>));
    const chips = () => container.querySelectorAll('[data-composer-remote-attachment-chip]');
    expect(chips()).toHaveLength(2);
    const target = chips()[1].querySelector('button')!;
    expect(target.type).toBe('button');
    expect(target.tabIndex).toBe(0);
    const initialLabel = target.getAttribute('aria-label');
    expect(initialLabel).toBeTruthy();
    await act(async () => { target.focus(); target.click(); });
    expect(setExcluded).toHaveBeenLastCalledWith('b', true);
    expect(chips()).toHaveLength(1);
    expect(container.querySelector('[data-composer-remote-attachment-excluded] button')).toBe(target);
    expect(document.activeElement).toBe(target);
    expect(target.getAttribute('aria-label')).not.toBe(initialLabel);
    await act(async () => target.click());
    expect(setExcluded).toHaveBeenLastCalledWith('b', false);
    expect(chips()).toHaveLength(2);
    expect(localRemove).not.toHaveBeenCalled();
    expect(preview).not.toHaveBeenCalled();
  });

  async function renderComposer(
    onSubmit: React.ComponentProps<typeof ConversationComposer>['onSubmit'],
    { prefill, readOnly = false }: { prefill?: React.ReactNode; readOnly?: boolean } = {},
  ) {
    container = document.body.appendChild(document.createElement('div'));
    root = createRoot(container);
    vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
    await act(async () => root.render(<TooltipProvider><ConversationComposerDraftBoundary>
      {prefill}
      <ReadOnlyExperience.Provider value={readOnly}>
        <ConversationComposer projectId="project" workspaceName="Project" workspaces={[{ projectId: 'project', workspacePath: 'C:/project', name: 'Project' }]}
          runMode={{ mode: 'direct', directConfig: { agentType: mockAgentRegistry.agents[0].agentType } }}
          agentRegistry={mockAgentRegistry} workflowTemplates={null} profiles={[]} busy={false} inlineContentMaxBytes={10} workLocation="main"
          onRunModeChange={vi.fn()} onLoadProfiles={async () => []} onSubmit={onSubmit} onOpenAgentManagement={vi.fn()}
          onOpenScheduledTasks={vi.fn()} onOpenRunModeSettings={vi.fn()} onWorkspaceChange={vi.fn()} onWorkLocationChange={vi.fn()} />
      </ReadOnlyExperience.Provider>
    </ConversationComposerDraftBoundary></TooltipProvider>));
    const textarea = container.querySelector('textarea')!;
    const input = (value: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea, value);
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const paste = async (text: string) => {
      const event = new Event('paste', { bubbles: true, cancelable: true });
      Object.defineProperty(event, 'clipboardData', { value: { getData: () => text } });
      await act(async () => { textarea.dispatchEvent(event); });
      return event.defaultPrevented;
    };
    return { textarea, input, paste, send: container.querySelector('.lucide-send')!.closest('button')! };
  }

  it('sends typed text inline, including a committed slash prefix, and only turns oversized paste into an attachment', async () => {
    const onSubmit = vi.fn().mockResolvedValue(null);
    const { textarea, input, paste, send } = await renderComposer(onSubmit);
    await input('  ordinary text  ');
    expect(await paste('short')).toBe(false);
    await act(async () => send.click());
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({
      content: 'ordinary text', attachmentPaths: undefined,
    }), null, []);
    expect(materialize).not.toHaveBeenCalled();

    await input('/status ');
    expect(textarea.value).toBe(' ');
    await input(`${textarea.value}check the project`);
    const text = 'oversized paste';
    expect(await paste(text)).toBe(true);
    expect(textarea.value).toBe(' check the project');
    expect(container.querySelectorAll('[data-composer-attachment-chip]')).toHaveLength(1);
    materialize.mockResolvedValue([{ path: 'C:/project/paste.txt' }]);
    await act(async () => {
      send.click();
      await vi.waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(2));
    });
    expect(materialize).toHaveBeenCalledWith([expect.objectContaining({ dataBase64: btoa(text) })]);
    expect(onSubmit).toHaveBeenLastCalledWith(expect.objectContaining({
      content: '/status check the project', attachmentPaths: ['C:/project/paste.txt'],
    }), null, [{ id: expect.any(String), name: materialize.mock.calls[0][0][0].name }]);
    expect(container.querySelector('[data-composer-attachment-chip]')).toBeNull();
  });

  it('blocks clipboard input before adding attachments to a read-only draft', async () => {
    const onSubmit = vi.fn();
    const { textarea, paste, send } = await renderComposer(onSubmit, { readOnly: true });
    expect(textarea.disabled).toBe(true);
    expect(await paste('oversized paste')).toBe(true);
    expect(container.querySelector('[data-composer-attachment-chip]')).toBeNull();
    expect(send.disabled).toBe(true);
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it('submits the same excluded IDs on retry, and clears them only after a successful send', async () => {
    const onSubmit = vi.fn<React.ComponentProps<typeof ConversationComposer>['onSubmit']>()
      .mockResolvedValueOnce('temporary failure').mockResolvedValueOnce(null);
    const seed = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'task', workspaceId: 'ws', title: 'Task', attachments: [
      { id: 'a', filename: 'req.zip', contentType: null },
    ] };
    function Prefill() {
      const { prefill } = useConversationComposerDraft();
      useEffect(() => prefill('requirement', seed), [prefill]);
      return null;
    }
    const { send, textarea, input } = await renderComposer(onSubmit, { prefill: <Prefill /> });
    expect(textarea.placeholder).toContain('@');
    const scrollIntoView = HTMLElement.prototype.scrollIntoView;
    HTMLElement.prototype.scrollIntoView = vi.fn();
    try {
      await input('/');
      expect(textarea.placeholder).toMatch(/@.*\//);
      await input('requirement');
    } finally {
      HTMLElement.prototype.scrollIntoView = scrollIntoView;
    }
    await act(async () => container.querySelector<HTMLButtonElement>('[data-composer-remote-attachment-chip] button')!.click());
    await act(async () => send.click());
    expect(container.textContent).toContain('temporary failure');
    expect(container.querySelector('[data-composer-remote-attachment-excluded]')).not.toBeNull();
    await act(async () => send.click());
    expect(onSubmit).toHaveBeenCalledTimes(2);
    for (const [input, binding] of onSubmit.mock.calls) {
      expect(input).not.toHaveProperty('excludedAttachmentIds');
      expect(binding).toEqual({ ...seed, excludedAttachmentIds: ['a'] });
    }
    expect(container.querySelector('[data-composer-remote-attachment-excluded]')).toBeNull();
    expect(send.disabled).toBe(true);
  });

  it('renders nothing when remote attachments are empty and no other context exists', async () => {
    await renderArea({
      attachments: [],
      onRemoveAttachment: vi.fn(),
      onPreviewAttachment: vi.fn(),
      remoteAttachments: { items: [], excludedIds: [], onSetExcluded: vi.fn() },
    });

    expect(container.querySelector('[data-composer-context-area]')).toBeNull();
  });

  it('renders remote chips alongside local attachments in the same context row', async () => {
    await renderArea({
      attachments: [{
        id: 'local-1',
        name: '本地备注.txt',
        size: 4,
        mime: 'text/plain',
        source: 'dialog',
      }],
      onRemoveAttachment: vi.fn(),
      onPreviewAttachment: vi.fn(),
      remoteAttachments: { items: [{ id: 'att-1', filename: '需求附件.zip', contentType: 'application/zip' }], excludedIds: [], disabled: true, onSetExcluded: vi.fn() },
    });

    expect(container.querySelector('[data-composer-attachment-chip]')).not.toBeNull();
    const remote = container.querySelector('[data-composer-remote-attachment-chip]');
    expect(remote?.textContent).toBe('需求附件.zip');
    expect(remote?.querySelector('button')?.disabled).toBe(true);
  });

  it('disables preview and open actions for unavailable restored references', async () => {
    const onPreviewAttachment = vi.fn();
    const onOpenWorkspaceFile = vi.fn();
    await renderArea({
      attachments: [{
        id: 'missing',
        name: 'missing.png',
        size: 0,
        mime: 'image/png',
        source: 'dialog',
        unavailable: true,
      }],
      workspaceFiles: [{
        id: 'missing-file',
        source: { kind: 'workspace', projectId: 'p', relativePath: 'src/missing.ts' },
        projectId: 'p',
        relativePath: 'src/missing.ts',
        name: 'missing.ts',
        byteLength: null,
        mimeType: 'text/plain',
        unavailable: true,
      }],
      onOpenWorkspaceFile,
      onRemoveAttachment: vi.fn(),
      onRemoveWorkspaceFile: vi.fn(),
      onPreviewAttachment,
    });

    const attachment = container.querySelector<HTMLButtonElement>('[data-composer-attachment-unavailable="true"]');
    const workspaceFile = container.querySelector<HTMLButtonElement>('[data-composer-workspace-file-unavailable="true"]');
    expect(attachment?.disabled).toBe(true);
    expect(workspaceFile?.disabled).toBe(true);
    attachment?.click();
    workspaceFile?.click();
    expect(onPreviewAttachment).not.toHaveBeenCalled();
    expect(onOpenWorkspaceFile).not.toHaveBeenCalled();
  });
});
