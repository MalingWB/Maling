/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('react-i18next', async (importOriginal) => ({
  ...await importOriginal<typeof import('react-i18next')>(),
  useTranslation: () => ({ t: (key: string) => key }),
}));

const dependencies = vi.hoisted(() => ({
  checkWorkflowDependency: vi.fn(), grantWorkflowDependency: vi.fn(), revokeWorkflowDependency: vi.fn(),
  pickWorkflowDependency: vi.fn(), listWorkflowDependencyServers: vi.fn(),
}));
vi.mock('../src/api', async importOriginal => ({
  ...await importOriginal<typeof import('../src/api')>(), ...dependencies,
}));

vi.mock('@xyflow/react', async () => {
  const { Fragment } = await import('react');
  const PassThrough = ({ children }: { children?: React.ReactNode }) => <Fragment>{children}</Fragment>;
  return {
    Controls: () => null,
    ControlButton: () => null,
    Background: () => null,
    BaseEdge: () => null,
    EdgeLabelRenderer: PassThrough,
    Handle: () => null,
    MarkerType: { ArrowClosed: 'arrowclosed' },
    NodeToolbar: PassThrough,
    Panel: PassThrough,
    Position: { Bottom: 'bottom', Left: 'left', Right: 'right', Top: 'top' },
    // Exercise the editor's public canvas events without measuring SVG paths in jsdom.
    ReactFlow: ({ nodes, edges, onNodeClick, onEdgeClick, children }: import('@xyflow/react').ReactFlowProps) => <>
      {nodes?.map(node => <button key={node.id} data-node={node.id} aria-pressed={!!node.selected}
        onClick={event => onNodeClick?.(event, node)}>{String(node.data.label)}</button>)}
      {edges?.map(edge => <button key={edge.id} data-from={edge.source} data-to={edge.target}
        onClick={event => onEdgeClick?.(event, edge)}>{String(edge.label ?? '')}</button>)}
      {children}
    </>,
    getSmoothStepPath: () => ['', 0, 0],
    useUpdateNodeInternals: () => () => undefined,
  };
});

vi.mock('@/components/workflowLayoutEngine', async () => {
  const { default: ELK } = await import('elkjs/lib/elk.bundled.js');
  return { workflowLayoutEngine: async () => new ELK() };
});

vi.mock('@/components/ui/resizable', async () => {
  const { Fragment } = await import('react');
  const PassThrough = ({ children }: { children?: React.ReactNode }) => <Fragment>{children}</Fragment>;
  return {
    ResizableHandle: () => null,
    ResizablePanel: PassThrough,
    ResizablePanelGroup: PassThrough,
  };
});

import { WorkflowEditor, parseWorkflowJson, validateWorkflowForSave, type WorkflowEditorSessionDraft } from '@/components/WorkflowEditor';
import { TooltipProvider } from '@/components/ui/tooltip';
import { readyWorkflowProfileCatalog } from '@/lib/workflow-profile-catalog';
import type { AgentRegistryVm, WorkflowDsl, WorkflowModelBindings } from '@/types';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const workflow: WorkflowDsl = {
  version: '0.1',
  id: 'json-authoring-workflow',
  entry: 'accept',
  control: {},
  nodes: [{
    type: 'worker',
    id: 'accept',
    executionSlotId: 'slot-accept',
    profile: 'pf-builtin-accept',
  }],
  edges: [{ from: 'accept', to: '$end', on: 'success' }],
};

const modelBindings: WorkflowModelBindings = {
  definitionRevision: 'definition-1',
  bindingRevision: 1,
  bindings: [{ executionSlotId: 'slot-accept', agentId: 'claude-acp' }],
};

const agentRegistry = {
  agents: [{
    agentType: 'claude-acp',
    displayName: 'Claude',
    iconKey: 'claude',
    diagnostic: { available: true },
    supportedModels: [],
    supportedModes: [],
    configOptions: [],
  }],
  catalog: [],
} as AgentRegistryVm;

let host: HTMLDivElement;
let root: Root;
const originalScrollIntoView = HTMLElement.prototype.scrollIntoView;
let originalClientWidth: PropertyDescriptor | undefined;

beforeEach(() => {
  originalClientWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientWidth');
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => 1024 });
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
  document.body.replaceChildren();
  if (!originalScrollIntoView) Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
  if (originalClientWidth) Object.defineProperty(HTMLElement.prototype, 'clientWidth', originalClientWidth);
  else delete (HTMLElement.prototype as HTMLElement & { clientWidth?: number }).clientWidth;
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe('WorkflowEditor JSON authoring', () => {
  const renderEditor = async (value: WorkflowDsl) => act(async () => root.render(
    <TooltipProvider><WorkflowEditor value={value} modelBindings={modelBindings} agentRegistry={agentRegistry}
      profileCatalog={readyWorkflowProfileCatalog([])} onSave={() => undefined} /></TooltipProvider>,
  ));
  const button = (text: string) => Array.from(host.querySelectorAll('button')).find(b => b.textContent === text);
  const json = () => host.querySelector<HTMLTextAreaElement>('textarea')!;
  const control = (selector: string) => host.querySelector<HTMLButtonElement>(selector)!;
  const click = (selector: string) => act(async () => control(selector).click());
  const type = (selector: string, text: string) => act(async () => {
    const field = host.querySelector<HTMLInputElement | HTMLTextAreaElement>(selector)!;
    const prototype = field instanceof HTMLInputElement ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(field, text);
    field.dispatchEvent(new InputEvent('input', { bubbles: true }));
  });
  const choose = async (label: string, value: string) => {
    HTMLElement.prototype.scrollIntoView ??= () => {};
    await act(async () => activateTab(control(`[data-worker-dependencies] [role="combobox"][aria-label="${label}"]`)));
    const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(el => el.textContent === value)!;
    await act(async () => option.click());
  };
  const profileCatalog = readyWorkflowProfileCatalog([{ id: 'pf-builtin-accept', name: 'Accept' }]);
  const projects = ['first', 'second'].map(projectId => ({ name: 'Project', workspacePath: `D:/${projectId}`, projectId }));
  const cli = { id: 'verify', kind: 'cli', name: 'check', usage: 'required', purpose: 'inspect output' } as const;
  const templateWorkflow = (kind: 'cli' | 'mcp' = 'cli'): WorkflowDsl => ({ ...workflow,
    nodes: workflow.nodes.map(node => node.type === 'worker' ? { ...node, dependencies: [{ ...cli, kind }] } : node) });
  const savedEditor = async (value: WorkflowDsl, projectId = 'first', updatedAt = 'updated') => {
    const template = { id: 'saved', name: 'Template', isBuiltIn: false, workflow: value, modelBindings, createdAt: 'created', updatedAt };
    await act(async () => root.render(<TooltipProvider><WorkflowEditor value={value} modelBindings={modelBindings}
      profileCatalog={profileCatalog} agentRegistry={agentRegistry} currentTemplateId={template.id}
      workflowTemplates={{ version: '1', templates: [template] }} dependencyProjects={projects} dependencyProjectId={projectId}
      focusNodeId="accept" focusDependencyId={cli.id} /></TooltipProvider>));
  };

  it('rejects malformed, duplicated and grant-bearing JSON but keeps valid unresolved definitions', () => {
    const value = templateWorkflow();
    expect(parseWorkflowJson(JSON.stringify(value))).toEqual(value);
    for (const items of [[{ ...cli, grant: { args: ['--run'] } }], [{ ...cli, digest: 'a'.repeat(64) }],
      [{ ...cli, purpose: '' }], [cli, cli], [null], 'bad', [{ ...cli, kind: 'script' }]]) {
      const malformed = { ...workflow, nodes: [{ ...workflow.nodes[0], dependencies: items }] } as WorkflowDsl;
      expect(parseWorkflowJson(JSON.stringify(malformed))).toBeNull();
      const result = validateWorkflowForSave(malformed, profileCatalog, agentRegistry.agents, key => key);
      expect(result.fieldErrors['node:accept:dependencies']).toContain('workflowDependency.invalid');
    }
    expect(parseWorkflowJson(JSON.stringify({ ...workflow, nodes: [{ type: 'ai-dynamic', id: 'plan', dependencies: [cli] }] }))).toBeNull();
    expect(dependencies.grantWorkflowDependency).not.toHaveBeenCalled();
  });

  it('commits an added dependency before immediate save, JSON switch and removal', async () => {
    const onSave = vi.fn();
    const snapshot: { current: WorkflowEditorSessionDraft | null } = { current: null };
    await act(async () => root.render(<TooltipProvider><WorkflowEditor value={workflow} modelBindings={modelBindings}
      agentRegistry={agentRegistry} profileCatalog={profileCatalog} onSave={onSave} sessionSnapshotRef={snapshot} /></TooltipProvider>));
    await click('[data-node="accept"]');
    await click('[data-dependency-add]');
    expect(control('[data-dependency-commit]').disabled).toBe(true);
    await type('[data-dependency-name]', cli.name);
    await type('[data-dependency-purpose]', cli.purpose);
    await click('[data-dependency-definition] [data-dependency-required]');
    await click('[data-dependency-commit]');
    const expected = { ...cli, id: expect.any(String) };
    expect(snapshot.current?.workflow.nodes[0]).toMatchObject({ dependencies: [expected] });
    await act(async () => button('workflowEditor.saveWorkflow')!.click());
    expect(onSave.mock.calls[0][0].nodes[0]).toMatchObject({ dependencies: [expected] });
    await act(async () => activateTab(button('JSON')!));
    expect(JSON.parse(json().value).nodes[0]).toMatchObject({ dependencies: [expected] });
    await act(async () => activateTab(button('workflowEditor.canvas')!));
    await click('[data-dependency-remove]');
    await act(async () => activateTab(button('JSON')!));
    expect(JSON.parse(json().value).nodes[0]).not.toHaveProperty('dependencies');
  });

  it('scopes user-triggered checks, grant and revocation to one saved project and revision', async () => {
    const value = templateWorkflow();
    const target = { templateId: 'saved', updatedAt: 'updated', workerId: 'accept', dependencyId: 'verify' };
    await savedEditor(value);
    expect(dependencies.checkWorkflowDependency).not.toHaveBeenCalled();
    expect(dependencies.listWorkflowDependencyServers).not.toHaveBeenCalled();
    let fail!: (error: unknown) => void;
    dependencies.checkWorkflowDependency.mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }));
    const check = control('[data-dependency-operation="check"]');
    await act(async () => { check.click(); check.click(); });
    expect(check.disabled).toBe(true);
    expect(check.querySelector('[role="status"]')).not.toBeNull();
    expect(dependencies.checkWorkflowDependency).toHaveBeenCalledExactlyOnceWith('first', target);
    await savedEditor(value, 'second');
    await act(async () => fail({ code: 'workflow-dependency.changed', params: {} }));
    expect(host.querySelector('[data-worker-dependencies] [role="alert"]')).toBeNull();
    await click('[data-dependency-operation="servers"]');
    await type('[data-dependency-args]', 'one argument\n--strict');
    dependencies.grantWorkflowDependency.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    await click('[data-dependency-operation="grant"]');
    expect(control('[data-dependency-operation="grant"]').disabled).toBe(false);
    await click('[data-dependency-operation="grant"]');
    expect(dependencies.grantWorkflowDependency).toHaveBeenLastCalledWith('second', target, { kind: 'cli', args: ['one argument', '--strict'] });
    expect(host.textContent).toContain('workflowDependency.granted');
    await click('[data-dependency-operation="revoke"]');
    expect(dependencies.revokeWorkflowDependency).toHaveBeenCalledExactlyOnceWith('second', target);
    expect(host.textContent).toContain('workflowDependency.revoked');
    await click('[data-dependency-replace]');
    await type('[data-dependency-purpose]', 'another verification');
    await click('[data-dependency-commit]');
    expect(control('[data-dependency-operation="check"]')).toBeNull();
    expect(host.textContent).toContain('workflowDependency.saveFirst');
    await act(async () => activateTab(button('JSON')!));
    expect(json().value).not.toContain('--strict');
    expect(JSON.parse(json().value).nodes[0].dependencies).toEqual([{ ...cli, purpose: 'another verification' }]);
  });

  it('never discovers MCP servers on render and recovers from a failed lookup without granting', async () => {
    await savedEditor(templateWorkflow('mcp'));
    expect(dependencies.listWorkflowDependencyServers).not.toHaveBeenCalled();
    dependencies.listWorkflowDependencyServers.mockRejectedValueOnce({ code: 'workflow-dependency.unavailable', params: {} })
      .mockResolvedValueOnce([{ id: 'mcp-a', name: 'Verifier' }]);
    await click('[data-dependency-operation="servers"]');
    expect(host.querySelector('[data-worker-dependencies] [role="alert"]')).not.toBeNull();
    await click('[data-dependency-operation="servers"]');
    expect(dependencies.listWorkflowDependencyServers).toHaveBeenLastCalledWith('first');
    expect(host.querySelector('[data-worker-dependencies] [role="alert"]')).toBeNull();
    expect(control('[data-dependency-operation="grant"]').disabled).toBe(true);
    expect(dependencies.grantWorkflowDependency).not.toHaveBeenCalled();
  });

  it('accepts an MCP grant only after selecting a configured server, tool and structured parameters', async () => {
    const value = templateWorkflow('mcp');
    await savedEditor(value);
    dependencies.listWorkflowDependencyServers.mockResolvedValueOnce([{ id: 'mcp-a', name: 'Verifier' }]);
    dependencies.grantWorkflowDependency.mockResolvedValueOnce(true);
    await click('[data-dependency-operation="servers"]');
    await choose('workflowDependency.server', 'Verifier · mcp-a');
    await type('[data-dependency-tool]', 'verify.status');
    await type('[data-dependency-args]', '[]');
    expect(control('[data-dependency-operation="grant"]').disabled).toBe(true);
    await type('[data-dependency-args]', '{"limit":1}');
    await click('[data-dependency-operation="grant"]');
    expect(dependencies.grantWorkflowDependency).toHaveBeenCalledExactlyOnceWith('first',
      { templateId: 'saved', updatedAt: 'updated', workerId: 'accept', dependencyId: cli.id },
      { kind: 'mcp', serverId: 'mcp-a', tool: 'verify.status', arguments: { limit: 1 } });
    expect(host.textContent).toContain('workflowDependency.granted');
    await savedEditor(value, 'first', 'new-revision');
    expect(host.textContent).not.toContain('workflowDependency.granted');
  });

  it('only retains a file returned by the picker after explicit confirmation', async () => {
    const picked = { kind: 'document', id: 'resource-1', name: 'readme.md', digest: 'a'.repeat(64), usage: 'optional', purpose: 'reference' };
    await savedEditor(templateWorkflow());
    await click('[data-dependency-add]');
    await choose('workflowDependency.method', 'workflowDependency.action.retain');
    let finish!: (item: typeof picked) => void;
    dependencies.pickWorkflowDependency.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    const pick = control('[data-dependency-pick]');
    await act(async () => { pick.click(); pick.click(); });
    expect(dependencies.pickWorkflowDependency).toHaveBeenCalledExactlyOnceWith('first', 'document');
    expect(pick.disabled).toBe(true);
    expect(pick.querySelector('[role="status"]')).not.toBeNull();
    await act(async () => finish(picked));
    expect(pick.disabled).toBe(false);
    expect(control('[data-dependency-commit]').disabled).toBe(true);
    await type('[data-dependency-purpose]', 'read notes');
    await click('[data-dependency-commit]');
    await act(async () => activateTab(button('JSON')!));
    expect(JSON.parse(json().value).nodes[0].dependencies).toEqual([cli, { ...picked, purpose: 'read notes' }]);
  });

  it('shows declared execution dependencies in the selected worker inspector', async () => {
    const dependency = { id: 'docs-1', kind: 'document', name: 'rules.md', purpose: 'check rules',
      usage: 'optional', digest: 'b'.repeat(64) } as const;
    await renderEditor({ ...workflow, nodes: workflow.nodes.map(node => node.type === 'worker'
      ? { ...node, dependencies: [dependency] } : node) });
    await act(async () => host.querySelector<HTMLButtonElement>('[data-node="accept"]')!.click());
    expect(host.querySelector('[data-worker-dependencies]')?.textContent).toContain(dependency.name);
  });

  it('keeps both boundaries selectable but not deletable in a new, empty workflow', async () => {
    await renderEditor({ ...workflow, nodes: [], edges: [], entry: '' });
    for (const label of ['workflowEditor.nodeLabels.start', 'workflowEditor.nodeLabels.end']) {
      const boundary = button(label);
      expect(boundary, label).toBeDefined();
      await act(async () => boundary!.click());
      expect(boundary?.getAttribute('aria-pressed')).toBe('true');
      expect(button('workflowEditor.deleteNode')?.disabled).toBe(true);
      await act(async () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete' })));
      expect(button(label)?.getAttribute('aria-pressed')).toBe('true');
    }
    expect(host.querySelectorAll('[data-from]')).toHaveLength(0);
    await act(async () => activateTab(button('JSON')!));
    expect(JSON.parse(json().value)).toMatchObject({ nodes: [], edges: [], entry: '' });
  });

  it('projects the declared entry on load and JSON apply without serializing the start link or changing retry edges', async () => {
    const value: WorkflowDsl = { ...workflow, nodes: [...workflow.nodes, { ...workflow.nodes[0], id: 'review' }],
      entry: 'review', edges: [{ from: 'accept', to: 'review', on: 'success' },
        { from: 'review', to: 'accept', on: 'failure' }, { from: 'review', to: '$end', on: 'success' }] };
    await renderEditor(value);
    const start = button('workflowEditor.nodeLabels.start')?.dataset.node;
    expect(start).toBeTruthy();
    expect(start).not.toBe('$entry');
    const link = () => Array.from(host.querySelectorAll<HTMLElement>('[data-from]')).find(e => e.dataset.from === start);
    expect(link()?.dataset.to).toBe('review');
    await act(async () => button('workflowEditor.nodeLabels.end')!.click());
    await act(async () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Backspace' })));
    await act(async () => activateTab(button('JSON')!));
    const saved = JSON.parse(json().value);
    expect(saved).toMatchObject({ entry: 'review', edges: value.edges });
    expect(saved.nodes.map((node: {id: string}) => node.id)).toEqual(['accept', 'review']);
    await act(async () => {
      setNativeTextareaValue(json(), JSON.stringify({ ...saved, entry: 'accept' }));
      json().dispatchEvent(new InputEvent('input', { bubbles: true }));
    });
    await act(async () => activateTab(button('workflowEditor.canvas')!));
    expect(link()?.dataset.to).toBe('accept');
    expect(host.querySelector('[data-from="review"][data-to="accept"]')).not.toBeNull();
  });

  it('drops a real edge selection when JSON replaces the workflow and keeps the disconnected End', async () => {
    await renderEditor(workflow);
    await act(async () => host.querySelector<HTMLButtonElement>('[data-from="accept"][data-to="$end"]')!.click());
    expect(button('workflowEditor.deleteEdge')?.disabled).toBe(false);
    const start = button('workflowEditor.nodeLabels.start')!;
    const entryLink = Array.from(host.querySelectorAll<HTMLButtonElement>('[data-from]')).find(e => e.dataset.from === start.dataset.node)!;
    await act(async () => entryLink.click());
    expect(start.getAttribute('aria-pressed')).toBe('true');
    expect(button('workflowEditor.deleteNode')?.disabled).toBe(true);
    await act(async () => host.querySelector<HTMLButtonElement>('[data-from="accept"][data-to="$end"]')!.click());
    await act(async () => activateTab(button('JSON')!));
    await act(async () => {
      setNativeTextareaValue(json(), JSON.stringify({ ...workflow, edges: [] }));
      json().dispatchEvent(new InputEvent('input', { bubbles: true }));
    });
    await act(async () => activateTab(button('workflowEditor.canvas')!));
    expect(button('workflowEditor.nodeLabels.end')).toBeDefined();
    expect(button('workflowEditor.deleteNode')?.disabled).toBe(true);
    expect(button('workflowEditor.deleteEdge')).toBeUndefined();
  });

  it('preserves a worker slot when pasted JSON is projected to the canvas', async () => {
    const onSessionDraftChange = vi.fn<(draft: WorkflowEditorSessionDraft) => void>();
    const initialSessionDraft: WorkflowEditorSessionDraft = {
      workflow,
      modelBindings,
      tab: 'json',
      jsonDraft: JSON.stringify(workflow, null, 2),
    };

    await act(async () => root.render(
      <TooltipProvider>
        <WorkflowEditor
          value={workflow}
          modelBindings={modelBindings}
          agentRegistry={agentRegistry}
          profileCatalog={readyWorkflowProfileCatalog([{ id: 'pf-builtin-accept', name: 'Accept' }])}
          initialSessionDraft={initialSessionDraft}
          onSessionDraftChange={onSessionDraftChange}
          onSave={() => undefined}
          showSaveAction={false}
        />
      </TooltipProvider>,
    ));

    const pastedWorkflow: WorkflowDsl = {
      ...workflow,
      nodes: workflow.nodes.map((node) => node.type === 'worker'
        ? { ...node, executionSlotId: undefined }
        : node),
    };
    const textarea = host.querySelector<HTMLTextAreaElement>('textarea');
    expect(textarea).not.toBeNull();

    await act(async () => {
      setNativeTextareaValue(textarea!, JSON.stringify(pastedWorkflow, null, 2));
      textarea!.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertFromPaste' }));
    });

    const canvasTab = Array.from(host.querySelectorAll<HTMLButtonElement>('[role="tab"]'))
      .find((button) => button.textContent === 'workflowEditor.canvas');
    expect(canvasTab).toBeDefined();
    await act(async () => activateTab(canvasTab!));
    await act(async () => new Promise((resolve) => window.setTimeout(resolve, 380)));

    const latestDraft = onSessionDraftChange.mock.calls.at(-1)?.[0];
    const accept = latestDraft?.workflow.nodes.find((node) => node.id === 'accept');
    expect(accept).toMatchObject({ type: 'worker', executionSlotId: 'slot-accept' });
    expect(host.textContent).not.toContain('workflowEditor.validationSlotRequired');
  });
});

function setNativeTextareaValue(textarea: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set;
  setter?.call(textarea, value);
}

function activateTab(tab: HTMLButtonElement) {
  tab.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
}
