/** @vitest-environment jsdom */

import { act } from 'react';
import { ReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { ConversationComposer } from '@/components/conversation/ConversationComposer';
import { ConversationComposerDraftBoundary } from '@/components/conversation/ConversationComposerDraftBoundary';
import { mockAgentRegistry } from '@/mockData';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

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

describe('conversation composer input', () => {
  let container: HTMLDivElement;
  let root: Root;

  afterEach(async () => {
    await act(async () => root.unmount());
    document.body.replaceChildren();
    vi.unstubAllGlobals();
    materialize.mockReset();
  });

  async function renderComposer(
    onSubmit: React.ComponentProps<typeof ConversationComposer>['onSubmit'],
    { readOnly = false }: { readOnly?: boolean } = {},
  ) {
    container = document.body.appendChild(document.createElement('div'));
    root = createRoot(container);
    vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
    await act(async () => root.render(<TooltipProvider><ConversationComposerDraftBoundary>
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

  it('shows the mention hint and adds the slash hint when commands load', async () => {
    const { textarea, input } = await renderComposer(vi.fn());
    expect(textarea.placeholder).toContain('@');
    const scrollIntoView = HTMLElement.prototype.scrollIntoView;
    HTMLElement.prototype.scrollIntoView = vi.fn();
    try {
      await input('/');
      expect(textarea.placeholder).toMatch(/@.*\//);
    } finally {
      HTMLElement.prototype.scrollIntoView = scrollIntoView;
    }
  });

  it('sends typed text inline, including a committed slash prefix, and only turns oversized paste into an attachment', async () => {
    const onSubmit = vi.fn().mockResolvedValue(null);
    const { textarea, input, paste, send } = await renderComposer(onSubmit);
    await input('  ordinary text  ');
    expect(await paste('short')).toBe(false);
    await act(async () => send.click());
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({
      content: 'ordinary text', attachmentPaths: undefined,
    }), [], undefined);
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
    }), [{ id: expect.any(String), name: materialize.mock.calls[0][0][0].name }], undefined);
    expect(container.querySelector('[data-composer-attachment-chip]')).toBeNull();
    expect(container.querySelector('[data-composer-context-area]')).toBeNull();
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
});
