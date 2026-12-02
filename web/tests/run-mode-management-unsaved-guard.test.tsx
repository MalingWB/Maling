/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  AgentRegistryVm,
  AutoTemplate,
  WorkflowDsl,
  WorkflowModelBindings,
  WorkflowTemplate,
  WorkflowTemplateStore,
} from '@/types';

const api = vi.hoisted(() => ({
  getAutoTemplates: vi.fn(),
  saveAutoTemplate: vi.fn(),
  updateAutoTemplate: vi.fn(),
  deleteAutoTemplate: vi.fn(),
  replaceAutoTemplates: vi.fn(),
  getWorkflowTemplates: vi.fn(),
  saveWorkflowTemplate: vi.fn(),
  updateWorkflowTemplate: vi.fn(),
  deleteWorkflowTemplate: vi.fn(),
  getProfiles: vi.fn(),
  getAgentRegistry: vi.fn(),
}));

vi.mock('@/api', () => ({ ...api }));

vi.mock('@/components/WorkflowEditor', () => ({
  WorkflowEditor: ({ value, modelBindings, onChange, sessionSnapshotRef }: {
    value: WorkflowDsl;
    modelBindings: WorkflowModelBindings;
    onChange?: (workflow: WorkflowDsl) => void;
    sessionSnapshotRef?: { current: unknown };
  }) => {
    if (sessionSnapshotRef) {
      sessionSnapshotRef.current = { workflow: value, modelBindings, tab: 'canvas', jsonDraft: JSON.stringify(value, null, 2) };
    }
    return (
      <div
        data-workflow-editor
        data-workflow-id={value.id}
        data-binding-revision={String(modelBindings.bindingRevision)}
        data-dirty-spy={onChange ? 'armed' : 'none'}
      />
    );
  },
  activeWorkflowEditorDefinition: (draft: { tab: string; workflow: WorkflowDsl; jsonDraft: string | null }) =>
    draft.tab === 'json' && draft.jsonDraft ? null : draft.workflow,
  validateWorkflowForSave: (workflow: WorkflowDsl) => ({ valid: true, issues: [], sanitizedWorkflow: workflow }),
}));

import { RunModeManagementPage } from '@/pages/RunModeManagementPage';
import { pickRunModeTemplate } from './helpers/run-mode-editor';
import { TooltipProvider } from '@/components/ui/tooltip';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;
vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
HTMLElement.prototype.scrollIntoView = () => {};

const WORKFLOW_DEFAULT: WorkflowDsl = {
  version: '0.1',
  id: 'workflow-default',
  entry: 'worker-1',
  control: {},
  nodes: [{ type: 'worker', id: 'worker-1', executionSlotId: 'slot-1', goal: 'Implement' }],
  edges: [],
};

const WORKFLOW_CUSTOM: WorkflowDsl = {
  ...WORKFLOW_DEFAULT,
  id: 'workflow-custom',
  entry: 'worker-custom',
  nodes: [{ type: 'worker', id: 'worker-custom', executionSlotId: 'slot-custom', goal: 'Custom work' }],
};

const WORKFLOW_B: WorkflowDsl = {
  ...WORKFLOW_DEFAULT,
  id: 'workflow-b',
  entry: 'worker-b',
  nodes: [{ type: 'worker', id: 'worker-b', executionSlotId: 'slot-b', goal: 'B work' }],
};

function templateStore(templates: WorkflowTemplate[], lastUsedTemplateId?: string | null): WorkflowTemplateStore {
  return { version: '0.1', lastUsedTemplateId: lastUsedTemplateId ?? null, lastCreatedWorkflow: null, templates };
}

const TEMPLATES = templateStore([
  {
    id: 'default',
    name: 'Default full workflow',
    isBuiltIn: true,
    workflow: WORKFLOW_DEFAULT,
    modelBindings: { definitionRevision: 'rev-default', bindingRevision: 1, bindings: [] },
    createdAt: '',
    updatedAt: '',
  },
  {
    id: 'custom-1',
    name: 'Custom workflow',
    isBuiltIn: false,
    workflow: WORKFLOW_CUSTOM,
    modelBindings: { definitionRevision: 'rev-custom', bindingRevision: 2, bindings: [] },
    createdAt: '',
    updatedAt: '',
  },
  {
    id: 'template-b',
    name: 'Template B',
    isBuiltIn: false,
    workflow: WORKFLOW_B,
    modelBindings: { definitionRevision: 'rev-b', bindingRevision: 3, bindings: [] },
    createdAt: '',
    updatedAt: '',
  },
]);

const AGENT_REGISTRY: AgentRegistryVm = {
  catalog: [],
  agents: [{
    agentType: 'claude-acp',
    displayName: 'Claude',
    command: 'claude',
    args: [],
    env: [],
    iconKey: 'claude',
    primaryAgentDir: '',
    projectPrimaryAgentDir: null,
    compatibleAgentDirs: [],
    supportsSystemPrompt: true,
    externalSessionSyncSupported: false,
    externalSessionSyncEnabled: false,
    diagnostic: { available: true },
    supportedModels: [{ id: 'model-1' }],
    supportedModes: [],
    configOptions: [],
  }],
};

const AUTO_TEMPLATE: AutoTemplate = {
  id: 'auto-template-1',
  name: 'AUTO preset',
  config: { agentStrategy: 'dynamic', agentType: 'claude-acp', bootstrapAgentType: 'claude-acp', availableAgents: [{ provider: 'claude-acp' }], allowedWorkflows: [], allowedProfiles: [] },
  createdAt: '',
  updatedAt: '',
};

const AUTO_TEMPLATE_B: AutoTemplate = {
  id: 'auto-template-b',
  name: 'AUTO preset B',
  config: { agentStrategy: 'fixed', agentType: 'claude-acp', allowedWorkflows: [], allowedProfiles: [] },
  createdAt: '',
  updatedAt: '',
};

let root: Root | null = null;
let container: HTMLElement | null = null;

beforeEach(() => {
  window.localStorage.clear();
  api.getAutoTemplates.mockResolvedValue({ version: '0.1', templates: [AUTO_TEMPLATE, AUTO_TEMPLATE_B] });
  api.getProfiles.mockResolvedValue({ profiles: [] });
  api.getAgentRegistry.mockResolvedValue(AGENT_REGISTRY);
  api.updateWorkflowTemplate.mockImplementation(async (id: string, workflow: WorkflowDsl) =>
    templateStore(TEMPLATES.templates.map((t) => (t.id === id ? { ...t, workflow } : t))));
  api.saveWorkflowTemplate.mockImplementation(async (name: string, workflow: WorkflowDsl) => templateStore([
    ...TEMPLATES.templates,
    { id: `saved-${name}`, name, isBuiltIn: false, workflow, modelBindings: { definitionRevision: '', bindingRevision: 0, bindings: [] }, createdAt: '', updatedAt: '' },
  ]));
  api.updateAutoTemplate.mockResolvedValue({ version: '0.1', templates: [AUTO_TEMPLATE] });
  api.saveAutoTemplate.mockResolvedValue({ version: '0.1', templates: [AUTO_TEMPLATE] });
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  container?.remove();
  container = null;
  document.body.replaceChildren();
  vi.clearAllMocks();
});

type PageProps = Parameters<typeof RunModeManagementPage>[0];

async function renderPage(props: Partial<PageProps> = {}) {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  const onRequestProjectDefault = props.onRequestProjectDefault ?? vi.fn().mockResolvedValue(undefined);
  const { initialTab: _initialTab, onRequestProjectDefault: _request, ...rest } = props;
  await act(async () => {
    root!.render(
      <TooltipProvider>
        <RunModeManagementPage
          initialTab={_initialTab ?? 'auto'}
          agentRegistry={AGENT_REGISTRY}
          workflowTemplates={TEMPLATES}
          {...rest}
          onRequestProjectDefault={onRequestProjectDefault}
        />
      </TooltipProvider>,
    );
  });
  return { container: container!, onRequestProjectDefault: onRequestProjectDefault as ReturnType<typeof vi.fn> };
}

async function switchTab(tab: 'workflow' | 'auto') {
  const button = container?.querySelector<HTMLButtonElement>(`[role="tab"][id$="-trigger-${tab}"]`);
  await act(async () => {
    button?.focus();
    button?.click();
  });
}

function discardDialog(): HTMLElement | null {
  // Radix portals dialogs to a body-level overlay host, not the mount container.
  return document.body.querySelector('[data-discard-draft-dialog="true"]') ?? null;
}

function dialogButton(kind: 'confirm' | 'cancel'): HTMLButtonElement | null {
  const dialog = discardDialog();
  if (!dialog) return null;
  return Array.from(dialog.querySelectorAll<HTMLButtonElement>('button'))
    .find((button) => button.dataset.discardAction === kind) ?? null;
}

async function clickDialog(kind: 'confirm' | 'cancel') {
  await act(async () => { dialogButton(kind)?.click(); });
}

const pickWorkflowTemplate = (name: string) => pickRunModeTemplate(container!, 'workflow', name);
const pickAutoTemplate = (name: string) => pickRunModeTemplate(container!, 'auto', name);
const startNewWorkflowDraft = () => pickWorkflowTemplate('新增模板');
const startNewAutoDraft = () => pickAutoTemplate('新增模板');

/** Simulates a user edit in the AUTO form (routing prompt textarea). */
async function editAutoRoutingPrompt(value: string) {
  const textarea = container?.querySelector<HTMLTextAreaElement>('textarea');
  expect(textarea).not.toBeNull();
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(textarea!, value);
    textarea!.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function autoRoutingPromptValue(): string {
  return (container?.querySelector('textarea') as HTMLTextAreaElement | null)?.value ?? '';
}

function workflowEditorId(): string | null {
  return container?.querySelector('[data-workflow-editor]')?.getAttribute('data-workflow-id') ?? null;
}

async function fillWorkflowTemplateName(value: string) {
  const nameInput = Array.from(container!.querySelectorAll<HTMLInputElement>('input'))
    .find((input) => input.placeholder === '新工作流名称');
  expect(nameInput).not.toBeNull();
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(nameInput!, value);
    nameInput!.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function clickSaveAsWorkflow() {
  const saveAs = Array.from(container!.querySelectorAll<HTMLButtonElement>('button'))
    .find((button) => button.textContent === '保存为新的工作流');
  await act(async () => { saveAs?.click(); });
}

describe('run mode management unsaved-changes guard', () => {
  it('prompts before a workflow draft with unsaved edits is replaced by another template', async () => {
    await renderPage({ initialTab: 'workflow' });

    // Start a blank draft (a new unsaved workflow), then attempt to select a
    // saved template: the guard must fire instead of silently discarding it.
    await startNewWorkflowDraft();
    await pickWorkflowTemplate('Template B');

    expect(discardDialog()).not.toBeNull();
    // The rendered dialog shows the localized copy for the guard keys.
    expect(discardDialog()!.textContent).toContain('放弃未保存的修改');
    expect(discardDialog()!.textContent).toContain('切换后，未保存的修改将丢失');
  });

  it.each(['workflow', 'auto'] as const)('guards a Forge handoff with dirty %s fields, including a hidden AUTO draft', async (dirtyTab) => {
    const onForgeTemplate = vi.fn();
    await renderPage({ initialTab: dirtyTab, onForgeTemplate });
    if (dirtyTab === 'auto') {
      await pickAutoTemplate(AUTO_TEMPLATE.name);
      await editAutoRoutingPrompt('keep these edits');
      await switchTab('workflow');
    } else {
      await fillWorkflowTemplateName('unsaved copy');
    }
    await pickWorkflowTemplate('对话式修改 Template B');
    expect(discardDialog()).not.toBeNull();
    expect(onForgeTemplate).not.toHaveBeenCalled();
    await clickDialog('cancel');
    expect(discardDialog()).toBeNull();
    expect(onForgeTemplate).not.toHaveBeenCalled();
    await pickWorkflowTemplate('对话式修改 Template B');
    await clickDialog('confirm');
    expect(onForgeTemplate.mock.calls).toEqual([['template-b', 'Template B', false]]);
  });

  it('cancel keeps the current draft and the dialog closes without discarding', async () => {
    await renderPage({ initialTab: 'workflow' });

    await startNewWorkflowDraft();
    await pickWorkflowTemplate('Template B');
    await clickDialog('cancel');

    expect(discardDialog()).toBeNull();
    // Still on the blank draft (no template selected), not Template B.
    expect(workflowEditorId()).toMatch(/^workflow-/);
    expect(workflowEditorId()).not.toBe('workflow-b');
  });

  it('confirm discards the workflow draft and switches to the selected template', async () => {
    await renderPage({ initialTab: 'workflow' });

    await startNewWorkflowDraft();
    await pickWorkflowTemplate('Template B');
    await clickDialog('confirm');

    expect(discardDialog()).toBeNull();
    expect(workflowEditorId()).toBe('workflow-b');
  });

  it('keeps edited AUTO fields when browsing another tab without any write or discard prompt', async () => {
    const { onRequestProjectDefault } = await renderPage({});
    await pickAutoTemplate(AUTO_TEMPLATE.name);
    await editAutoRoutingPrompt('route work to claude');
    await switchTab('workflow');
    expect(discardDialog()).toBeNull();
    expect(container!.querySelector('[data-workflow-editor]')).not.toBeNull();
    await switchTab('auto');
    expect(autoRoutingPromptValue()).toBe('route work to claude');
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
  });

  it('prompts before selecting another AUTO template while the current draft is edited', async () => {
    await renderPage({});

    await pickAutoTemplate(AUTO_TEMPLATE.name);
    await editAutoRoutingPrompt('route work to claude');
    await pickAutoTemplate('AUTO preset B');

    expect(discardDialog()).not.toBeNull();
  });

  it('requesting a project default does not mark the shared AUTO template draft clean', async () => {
    const { onRequestProjectDefault } = await renderPage({ initialTab: 'auto' });
    await pickAutoTemplate(AUTO_TEMPLATE.name);
    await editAutoRoutingPrompt('new project routing');
    await act(async () => container!.querySelector<HTMLButtonElement>('[data-apply-project-default]')!.click());
    expect(onRequestProjectDefault).toHaveBeenCalledOnce();
    expect(api.updateAutoTemplate).not.toHaveBeenCalled();
    await pickAutoTemplate(AUTO_TEMPLATE_B.name);
    expect(discardDialog()).not.toBeNull();
    await clickDialog('cancel');
    expect(autoRoutingPromptValue()).toBe('new project routing');
  });

  it('prompts before starting a new AUTO template draft over unsaved edits', async () => {
    await renderPage({});

    await pickAutoTemplate(AUTO_TEMPLATE.name);
    await editAutoRoutingPrompt('route work to claude');
    await startNewAutoDraft();

    expect(discardDialog()).not.toBeNull();
  });

  it('does not prompt when the AUTO form is clean', async () => {
    await renderPage({});

    await switchTab('workflow');
    expect(discardDialog()).toBeNull();
    expect(container!.querySelector('[data-workflow-editor]')).not.toBeNull();

    await switchTab('auto');
    await pickAutoTemplate('AUTO preset');
    expect(discardDialog()).toBeNull();
  });

  it('keeps an edited AUTO draft across page re-renders without a reset', async () => {
    // The shared editor is project-independent: nothing outside may reset it.
    const { onRequestProjectDefault } = await renderPage({});
    await pickAutoTemplate(AUTO_TEMPLATE.name);
    await editAutoRoutingPrompt('route work to claude');

    // Re-render with a new callback identity (wrapper state change).
    await act(async () => {
      root!.render(
        <TooltipProvider>
          <RunModeManagementPage
            initialTab="auto"
            agentRegistry={AGENT_REGISTRY}
            workflowTemplates={TEMPLATES}
            onRequestProjectDefault={vi.fn()}
          />
        </TooltipProvider>,
      );
    });
    expect(autoRoutingPromptValue()).toBe('route work to claude');
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
  });

  it('restores the persisted state after a confirmed discard and stays clean afterwards', async () => {
    await renderPage({ initialTab: 'workflow' });

    // A blank draft over the default template is unsaved work: selecting
    // another template prompts; confirm discards the draft.
    await startNewWorkflowDraft();
    await pickWorkflowTemplate('Custom workflow');
    expect(discardDialog()).not.toBeNull();
    await clickDialog('confirm');
    expect(workflowEditorId()).toBe('workflow-custom');

    // After the discard the selection is clean: switching back is prompt-free.
    // (The built-in template renders under its localized display name.)
    await pickWorkflowTemplate('默认完整工作流');
    expect(discardDialog()).toBeNull();
    expect(workflowEditorId()).toBe('workflow-default');
  });

  it('allows another workflow selection without prompting after a successful shared template save', async () => {
    await renderPage({ initialTab: 'workflow' });

    await fillWorkflowTemplateName('Saved copy');
    await clickSaveAsWorkflow();
    expect(api.saveWorkflowTemplate).toHaveBeenCalledOnce();
    await pickWorkflowTemplate('Template B');
    expect(discardDialog()).toBeNull();
    expect(workflowEditorId()).toBe(WORKFLOW_B.id);
  });

  it('keeps prompting while an async save is pending and blocks a conflicting discard', async () => {
    let releaseSave: (() => void) | null = null;
    api.saveWorkflowTemplate.mockImplementation(async (name: string, workflow: WorkflowDsl) => new Promise<WorkflowTemplateStore>((resolve) => {
      releaseSave = () => resolve(templateStore([
        ...TEMPLATES.templates,
        { id: `saved-${name}`, name, isBuiltIn: false, workflow, modelBindings: { definitionRevision: '', bindingRevision: 0, bindings: [] }, createdAt: '', updatedAt: '' },
      ]));
    }));

    await renderPage({ initialTab: 'workflow' });
    await fillWorkflowTemplateName('Slow save');
    await clickSaveAsWorkflow();

    // While the save is in flight, a template switch still prompts.
    await pickWorkflowTemplate('Template B');
    expect(discardDialog()).not.toBeNull();
    expect(dialogButton('confirm')?.disabled).toBe(true);
    await clickDialog('confirm');
    expect(workflowEditorId()).not.toBe('workflow-b');

    await act(async () => releaseSave?.());
    expect(dialogButton('confirm')?.disabled).toBe(false);
    await clickDialog('confirm');
    expect(workflowEditorId()).toBe('workflow-b');
  });

  it('keeps the dialog consistent when the library resets underneath the draft', async () => {
    const { onRequestProjectDefault } = await renderPage({});

    await pickAutoTemplate(AUTO_TEMPLATE.name);
    await editAutoRoutingPrompt('route work to claude');
    await pickAutoTemplate('AUTO preset B');
    expect(discardDialog()).not.toBeNull();

    await act(async () => root!.render(<TooltipProvider><RunModeManagementPage initialTab="auto"
      workflowTemplates={templateStore([TEMPLATES.templates[0]])} agentRegistry={AGENT_REGISTRY}
      onRequestProjectDefault={onRequestProjectDefault} /></TooltipProvider>));
    expect(discardDialog()).not.toBeNull();
    await clickDialog('cancel');
    expect(autoRoutingPromptValue()).toBe('route work to claude');
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
  });
});
