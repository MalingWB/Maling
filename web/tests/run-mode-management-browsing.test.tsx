/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  AgentRegistryVm,
  AutoTemplate,
  ConversationAutoConfigVm,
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
  WorkflowEditor: ({ value, modelBindings, focusNodeId }: { value: WorkflowDsl; modelBindings: WorkflowModelBindings; focusNodeId?: string }) => (
    <div
      data-workflow-editor
      data-focus-node={focusNodeId}
      data-workflow-id={value.id}
      data-binding-revision={String(modelBindings.bindingRevision)}
    />
  ),
  activeWorkflowEditorDefinition: (draft: { tab: string; workflow: WorkflowDsl; jsonDraft: string | null }) =>
    draft.tab === 'json' && draft.jsonDraft ? null : draft.workflow,
  validateWorkflowForSave: (workflow: WorkflowDsl) => ({ valid: true, issues: [], sanitizedWorkflow: workflow }),
}));

import { RunModeManagementPage } from '@/pages/RunModeManagementPage';
import { pickRunModeTemplate } from './helpers/run-mode-editor';
import { TooltipProvider } from '@/components/ui/tooltip';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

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
    diagnostic: { available: true, status: 'ok', checkedAt: '' },
    supportedModels: [{ id: 'model-1', name: 'Model 1' }],
    supportedModes: [],
    configOptions: [],
  }],
};

const AUTO_TEMPLATE: AutoTemplate = {
  id: 'auto-template-1',
  name: 'AUTO preset',
  config: autoConfig({ globalGoal: 'not a project default' }),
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

function autoConfig(overrides: Partial<ConversationAutoConfigVm> = {}): ConversationAutoConfigVm {
  return {
    agentStrategy: 'dynamic',
    agentType: 'claude-acp',
    bootstrapAgentType: 'claude-acp',
    routingPrompt: '',
    availableAgents: [{ provider: 'claude-acp' }],
    allowedWorkflows: [],
    allowedProfiles: [],
    ...overrides,
  };
}

let root: Root | null = null;
let container: HTMLElement | null = null;

beforeEach(() => {
  window.localStorage.clear();
  api.getAutoTemplates.mockResolvedValue({ version: '0.1', templates: [AUTO_TEMPLATE, AUTO_TEMPLATE_B] });
  api.getProfiles.mockResolvedValue({ profiles: [] });
  api.getAgentRegistry.mockResolvedValue(AGENT_REGISTRY);
  api.updateWorkflowTemplate.mockImplementation(async (_id: string, workflow: WorkflowDsl) =>
    templateStore(TEMPLATES.templates.map((t) => (t.id === 'custom-1' ? { ...t, workflow } : t))));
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
  vi.clearAllMocks();
});

type PageProps = Parameters<typeof RunModeManagementPage>[0];

async function renderPage(props: Partial<PageProps> = {}) {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  const onRequestProjectDefault = props.onRequestProjectDefault ?? vi.fn().mockResolvedValue(undefined);
  await act(async () => {
    root!.render(
      <TooltipProvider>
        <RunModeManagementPage
          initialTab="auto"
          agentRegistry={AGENT_REGISTRY}
          workflowTemplates={TEMPLATES}
          {...props}
          onRequestProjectDefault={onRequestProjectDefault as PageProps['onRequestProjectDefault']}
        />
      </TooltipProvider>,
    );
  });
  return { container: container!, onRequestProjectDefault: onRequestProjectDefault as ReturnType<typeof vi.fn> };
}

function switchTab(tab: 'workflow' | 'auto') {
  const button = container?.querySelector<HTMLButtonElement>(`[role="tab"][id$="-trigger-${tab}"]`);
  if (button) {
    return act(async () => {
      button.focus();
      button.click();
    });
  }
  return Promise.resolve();
}

function applyButton(): HTMLButtonElement | null {
  return container?.querySelector<HTMLButtonElement>('[data-apply-project-default="true"]') ?? null;
}

function clickApply() {
  const button = applyButton();
  return act(async () => { button?.click(); });
}

// The page is project-independent: project selection, target run-mode reads
// and saves live in the wrapper (app-run-mode-management-scope).

describe('run mode management browsing contract', () => {
  it('does not emit a project default when switching tabs or browsing templates', async () => {
    const { onRequestProjectDefault } = await renderPage({});

    await switchTab('workflow');
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
    await switchTab('auto');
    expect(onRequestProjectDefault).not.toHaveBeenCalled();

    await switchTab('workflow');
    await pickRunModeTemplate(container!, 'workflow', 'Custom workflow');
    expect(container!.querySelector('[data-workflow-editor]')?.getAttribute('data-workflow-id')).toBe(WORKFLOW_CUSTOM.id);
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
    expect(api.updateWorkflowTemplate).not.toHaveBeenCalled();

    // Browsing an AUTO template through the picker.
    await switchTab('auto');
    await pickRunModeTemplate(container!, 'auto', AUTO_TEMPLATE_B.name);
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
    expect(api.updateAutoTemplate).not.toHaveBeenCalled();
  });

  it('emits the viewed workflow tab selection as a minimal patch on explicit apply', async () => {
    const { onRequestProjectDefault } = await renderPage({ initialTab: 'workflow' });
    await pickRunModeTemplate(container!, 'workflow', 'Custom workflow');

    expect(applyButton()).not.toBeNull();
    await clickApply();

    expect(onRequestProjectDefault).toHaveBeenCalledOnce();
    const [patch, label] = onRequestProjectDefault.mock.calls[0] as [{ mode: string; workflowTemplateId?: string; autoConfig?: unknown }, string];
    // Minimal patch: only the workflow side, no run-mode carryover fields.
    expect(patch).toEqual({ mode: 'workflow', workflowTemplateId: 'custom-1' });
    expect(label).toBe('Custom workflow');
  });

  it('emits the viewed AUTO tab config as a minimal patch on explicit apply', async () => {
    const { onRequestProjectDefault } = await renderPage({});
    await pickRunModeTemplate(container!, 'auto', AUTO_TEMPLATE.name);

    await clickApply();

    expect(onRequestProjectDefault).toHaveBeenCalledOnce();
    const [patch, label] = onRequestProjectDefault.mock.calls[0] as [{ mode: string; autoConfig?: ConversationAutoConfigVm }, string];
    expect(patch.mode).toBe('auto');
    // AUTO patch carries only template-level fields: no globalGoal.
    expect(patch.autoConfig).toMatchObject({ agentStrategy: 'dynamic', agentType: 'claude-acp' });
    expect(patch.autoConfig!.globalGoal).toBeUndefined();
    expect((patch as { workflowTemplateId?: unknown }).workflowTemplateId).toBeUndefined();
    expect(label).toBe('AUTO模式');
  });

  it('blocks apply with an error notice instead of emitting when the AUTO config is invalid', async () => {
    // A saved AUTO template with a ghost agent: applying it must be blocked.
    api.getAutoTemplates.mockResolvedValue({ version: '0.1', templates: [{ ...AUTO_TEMPLATE, config: { agentStrategy: 'fixed', agentType: 'ghost-agent', allowedWorkflows: [], allowedProfiles: [] } }] });
    const { onRequestProjectDefault } = await renderPage({});

    await pickRunModeTemplate(container!, 'auto', AUTO_TEMPLATE.name);

    await clickApply();

    expect(onRequestProjectDefault).not.toHaveBeenCalled();
    // The validator blocks the apply with the missing-agent error (zh-CN copy).
    expect(container!.textContent).toContain('ghost-agent');
  });

  it('reports a rejected apply and leaves the form available to retry', async () => {
    const onRequestProjectDefault = vi.fn().mockRejectedValueOnce(new Error('write refused')).mockResolvedValueOnce(undefined);
    await renderPage({ initialTab: 'auto', onRequestProjectDefault });
    await pickRunModeTemplate(container!, 'auto', AUTO_TEMPLATE.name);
    await clickApply();
    expect(container!.textContent).toContain('write refused');
    expect(applyButton()?.disabled).toBe(false);
    await clickApply();
    expect(onRequestProjectDefault).toHaveBeenCalledTimes(2);
    expect(container!.textContent).not.toContain('write refused');
  });

  it('offers to update an AUTO template only when a saved shared template is selected', async () => {
    const { onRequestProjectDefault } = await renderPage({ initialTab: 'auto' });
    const saveCurrent = () => Array.from(container!.querySelectorAll('button')).find(button => button.textContent === '保存修改');
    expect(saveCurrent()).toBeUndefined();
    await pickRunModeTemplate(container!, 'auto', AUTO_TEMPLATE.name);
    await act(async () => saveCurrent()!.click());
    expect(api.updateAutoTemplate).toHaveBeenCalledOnce();
    expect(api.updateAutoTemplate.mock.calls[0][0]).toBe(AUTO_TEMPLATE.id);
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
  });

  it('shows the apply action as disabled when no project default request channel exists', async () => {
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <TooltipProvider>
          <RunModeManagementPage
            initialTab="auto"
            agentRegistry={AGENT_REGISTRY}
            workflowTemplates={TEMPLATES}
          />
        </TooltipProvider>,
      );
    });
    const button = applyButton();
    expect(button).not.toBeNull();
    expect(button?.disabled).toBe(true);
    await act(async () => { button?.click(); });
    expect(api.updateAutoTemplate).not.toHaveBeenCalled();
    expect(api.updateWorkflowTemplate).not.toHaveBeenCalled();
  });

  it('keeps the AUTO form edits when the page re-renders with different workflow templates', async () => {
    await renderPage({});
    await pickRunModeTemplate(container!, 'auto', AUTO_TEMPLATE.name);
    const routing = container!.querySelector<HTMLTextAreaElement>('textarea');
    expect(routing).not.toBeNull();
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set;
      setter?.call(routing, 'route work to claude');
      routing!.dispatchEvent(new Event('input', { bubbles: true }));
    });

    // A workflow template library refresh must not reset the AUTO draft.
    await act(async () => {
      root!.render(
        <TooltipProvider>
          <RunModeManagementPage
            initialTab="auto"
            agentRegistry={AGENT_REGISTRY}
            workflowTemplates={templateStore([TEMPLATES.templates[0]])}
            onRequestProjectDefault={() => undefined}
          />
        </TooltipProvider>,
      );
    });
    expect((container!.querySelector('textarea') as HTMLTextAreaElement).value).toBe('route work to claude');
  });

  it('opens the requested repair template instead of the last-used workflow on cold entry', async () => {
    await renderPage({ initialTab: 'workflow', workflowTemplates: { ...TEMPLATES, lastUsedTemplateId: 'default' },
      openTemplateId: 'default', repairTarget: { workflowTemplateId: 'custom-1', nodeId: 'worker-1' } });
    const editor = container!.querySelector('[data-workflow-editor]');
    expect(editor?.getAttribute('data-workflow-id')).toBe(WORKFLOW_CUSTOM.id);
    expect(editor?.getAttribute('data-focus-node')).toBe('worker-1');
  });

  it('does not fetch the AUTO template catalog while only the workflow tab is viewed', async () => {
    api.getAutoTemplates.mockClear();
    await renderPage({ initialTab: 'workflow' });
    expect(api.getAutoTemplates).not.toHaveBeenCalled();

    // First visit to the AUTO tab loads the catalog exactly once.
    await switchTab('auto');
    expect(api.getAutoTemplates).toHaveBeenCalledTimes(1);
    await switchTab('workflow');
    await switchTab('auto');
    expect(api.getAutoTemplates).toHaveBeenCalledTimes(1);
  });

  it('reuses an in-flight AUTO catalog read when the first visit is interrupted', async () => {
    const { promise, resolve } = Promise.withResolvers<{ version: string; templates: AutoTemplate[] }>();
    api.getAutoTemplates.mockReturnValueOnce(promise);
    await renderPage({ initialTab: 'auto' });
    await switchTab('workflow');
    await switchTab('auto');
    expect(api.getAutoTemplates).toHaveBeenCalledTimes(1);
    await act(async () => resolve({ version: '0.1', templates: [AUTO_TEMPLATE] }));
    await pickRunModeTemplate(container!, 'auto', AUTO_TEMPLATE.name);
    expect(container!.querySelector('textarea')).not.toBeNull();
  });

  it('disables apply while the workflow editor draft has unsaved edits', async () => {
    const { onRequestProjectDefault } = await renderPage({ initialTab: 'workflow' });
    const applyBefore = applyButton();
    expect(applyBefore).not.toBeNull();
    expect(applyBefore?.disabled).toBe(false);

    // Start a new blank workflow template: it is a draft with no saved
    // template id, so applying must be blocked.
    await pickRunModeTemplate(container!, 'workflow', '新增模板');

    const applyAfter = applyButton();
    expect(applyAfter?.disabled).toBe(true);
    await clickApply();
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
  });

  it('keeps workflow template saving out of the project default emit path', async () => {
    const { onRequestProjectDefault } = await renderPage({ initialTab: 'workflow' });

    await act(async () => {
      const nameInput = Array.from(container!.querySelectorAll<HTMLInputElement>('input'))
        .find((input) => input.placeholder === '新工作流名称');
      if (nameInput) {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
        setter?.call(nameInput, 'Saved copy');
        nameInput.dispatchEvent(new Event('input', { bubbles: true }));
      }
    });
    const saveAs = Array.from(container!.querySelectorAll<HTMLButtonElement>('button'))
      .find((button) => button.textContent === '保存为新的工作流') ?? null;
    await act(async () => { saveAs?.click(); });

    await act(async () => {});
    expect(api.saveWorkflowTemplate).toHaveBeenCalledOnce();
    expect(onRequestProjectDefault).not.toHaveBeenCalled();
  });

  it('applies the saved clean workflow template, not the dirty editor draft, on explicit apply', async () => {
    const { onRequestProjectDefault } = await renderPage({ initialTab: 'workflow' });

    await pickRunModeTemplate(container!, 'workflow', '新增模板');
    expect(applyButton()?.disabled).toBe(true);
    await pickRunModeTemplate(container!, 'workflow', 'Custom workflow');
    await act(async () => document.querySelector<HTMLButtonElement>('[data-discard-action="confirm"]')!.click());
    expect(applyButton()?.disabled).toBe(false);
    await clickApply();
    expect(onRequestProjectDefault).toHaveBeenCalledOnce();
    expect(onRequestProjectDefault.mock.calls[0][0]).toEqual({ mode: 'workflow', workflowTemplateId: 'custom-1' });
  });
});
