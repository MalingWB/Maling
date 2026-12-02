import React from 'react';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import type { WorkflowDsl } from '@/types';
import { ReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { autoNoticeAutoDismiss, autoNoticeDismissDelay, createBlankAutoTemplateEditorState, createBlankWorkflowTemplateEditorState, findSavedWorkflowTemplate, isNoAutoTemplateSelected, RunModeManagementPage, RunModeTabsToolbar, templatePickerSavedListClass, TemplateActionRow } from '@/pages/RunModeManagementPage';
import { pruneMissingAutoAllowedProfileIds, pruneMissingAutoAllowedWorkflowIds, pruneMissingAutoConfigReferences } from '@/lib/run-mode-validation';
import { workflowTemplateDisplayName } from '@/lib/workflow-template';
import { ProjectRunModeDefault } from '@/lib/conversation-run-mode-config';

const pageSource = readFileSync(fileURLToPath(new URL('../src/pages/RunModeManagementPage.tsx', import.meta.url)), 'utf8');

describe('RunModeTabsToolbar', () => {
  it('disables both persistence actions only in the Demo boundary', () => {
    const row = React.createElement(TemplateActionRow, {
      label: 'Template', picker: null, saving: false, saveCurrentLabel: 'Save', savingLabel: 'Saving',
      onSaveCurrent: () => undefined, name: 'Temporary template', namePlaceholder: 'Name',
      onNameChange: () => undefined, saveAsLabel: 'Save as', onSaveAs: () => undefined,
    });
    expect(renderToStaticMarkup(row)).not.toContain('disabled=""');
    const demo = renderToStaticMarkup(React.createElement(ReadOnlyExperience.Provider, { value: true }, row));
    expect(demo.match(/disabled=""/g)).toHaveLength(2);
  });
  it('renders a title-only page header, without a mode description or duplicate back action', () => {
    const html = renderToStaticMarkup(
      React.createElement(RunModeManagementPage, {
        agentRegistry: null,
        workflowTemplates: null,
      }),
    );
    const header = html.match(/<header[\s\S]*?<\/header>/)?.[0] ?? '';

    expect(header).toContain('<h1');
    expect(header).not.toContain('text-muted-foreground');
    expect(header).not.toContain('<button');
  });

  it('replaces project scope controls with the execution-plan save bar inside a run context', () => {
    const runContext = { projectId: 'project-a', taskId: 'task-a', taskUuid: 'uuid-a', runId: 'run-a' };
    const html = renderToStaticMarkup(
      React.createElement(RunModeManagementPage, {
        runContext,
        agentRegistry: null,
        workflowTemplates: null,
        initialTab: 'auto',
      }),
    );

    expect(html).toContain('data-execution-plan-save-bar="loading"');
    expect(html).not.toContain('data-auto-template-library');
    expect(html).not.toContain('data-testid="run-mode-tabs-toolbar"');
    expect(html).not.toContain('data-testid="run-mode-project-selector"');
    expect(html).not.toContain('data-apply-project-default');
  });

  it('renders the project-independent editor without any project run-mode wiring', () => {
    const html = renderToStaticMarkup(
      React.createElement(RunModeManagementPage, {
        agentRegistry: null,
        workflowTemplates: null,
      }),
    );

    // The standalone editor owns tabs + apply emit only; project selection,
    // project run-mode reads and saves belong to the wrapper.
    expect(html).toContain('data-testid="run-mode-tabs-toolbar"');
    expect(html).toContain('data-apply-project-default="true"');
    expect(html).not.toContain('data-testid="run-mode-project-selector"');
    expect(html).not.toContain('data-project-default-summary');
  });

  it('keeps the page free of project persistence and project identity props', () => {
    // The page emits an apply request; it never persists a project run mode
    // itself and knows no project identity.
    expect(pageSource).not.toMatch(/^  projectId[?:]/m); // runContext legitimately carries a project id
    expect(pageSource).not.toContain('workspaceName');
    expect(pageSource).not.toContain('onProjectChange');
    expect(pageSource).toContain('onRequestProjectDefault');
    expect(pageSource).toContain('ProjectRunModeDefault');
  });

  it('renders mode tabs as navigation without a save action', () => {
    const html = renderToStaticMarkup(
      React.createElement(RunModeTabsToolbar, {
        mode: 'auto',
        onModeChange: () => undefined,
        workflowLabel: '工作流模板',
        autoLabel: 'AUTO 设置',
      }),
    );

    expect(html).toContain('data-testid="run-mode-tabs-toolbar"');
    expect(html).toContain('工作流模板');
    expect(html).toContain('AUTO 设置');
    expect(html).not.toContain('Direct');
    expect(html).not.toContain('保存</button>');
    expect(html).not.toContain('已保存');
  });

  it('creates an editable blank workflow draft for a new workflow template', () => {
    const draft = createBlankWorkflowTemplateEditorState();

    expect(draft.templateId).toBeNull();
    expect(draft.saveName).toBe('');
    expect(draft.workflow).toMatchObject({
      version: '0.1',
      entry: '',
      control: {},
      nodes: [],
      edges: [],
    });
    expect(draft.workflow.id).toMatch(/^workflow-/);
  });

  it('keeps workflow profile validation and template saves pending until profiles load', () => {
    expect(pageSource).toContain('profileCatalog={profileCatalog}');
    expect(pageSource).toContain("saveCurrentDisabled={profileCatalog.status !== 'ready' || wfSaveCurrentDisabled}");
    expect(pageSource).toContain("saveAsDisabled={profileCatalog.status !== 'ready'}");
    expect(pageSource).toContain('profileCatalog.error.message');
    expect(pageSource).toContain('profileCatalog.retry');
  });

  it('creates an independent empty AUTO draft for a new template', () => {
    expect(createBlankAutoTemplateEditorState()).toMatchObject({
      agentStrategy: 'fixed',
      agentType: '',
      allowedWorkflows: [],
      allowedProfiles: [],
      activeTemplateId: '',
      activeTemplateName: '',
      control: { maxDynamicNodes: 20, maxWorkflowInvocations: 10 },
    });
  });

  it('resolves a newly saved workflow by its name instead of template array position', () => {
    const templates = {
      version: '0.1',
      lastUsedTemplateId: 'default',
      lastCreatedWorkflow: null,
      templates: [
        { id: 'new-template', name: '新增工作流', workflow: { id: 'workflow-new' } as WorkflowDsl, createdAt: '', updatedAt: '' },
        { id: 'default', name: '默认完整工作流', isBuiltIn: true, workflow: { id: 'workflow-default' } as WorkflowDsl, createdAt: '', updatedAt: '' },
      ],
    };

    expect(findSavedWorkflowTemplate(templates, '新增工作流')?.id).toBe('new-template');
  });

  it('does not select “no template” while a new AUTO template draft is active', () => {
    expect(isNoAutoTemplateSelected('', true)).toBe(false);
    expect(isNoAutoTemplateSelected('', false)).toBe(true);
    expect(isNoAutoTemplateSelected('saved-template', false)).toBe(false);
  });

  it('limits both template pickers to a scrollable saved-template list', () => {
    expect(templatePickerSavedListClass).toContain('max-h-64');
    expect(templatePickerSavedListClass).toContain('overflow-auto');
  });

  it('auto-dismisses successful and warning AUTO notices but keeps errors visible', () => {
    expect(autoNoticeAutoDismiss('success')).toBe(true);
    expect(autoNoticeAutoDismiss('error')).toBe(false);
    expect(autoNoticeAutoDismiss('warning')).toBe(true);
    expect(autoNoticeDismissDelay('success')).toBe(3000);
    expect(autoNoticeDismissDelay('warning')).toBe(5000);
  });

  it('removes only AUTO workflow references that no longer resolve', () => {
    const result = pruneMissingAutoAllowedWorkflowIds(
      ['task-workflow', 'missing-workflow', '  custom-workflow  '],
      {
        version: '0.1',
        lastUsedTemplateId: 'default',
        lastCreatedWorkflow: null,
        templates: [
          { id: 'default', name: '默认完整工作流', isBuiltIn: true, workflow: { id: 'task-workflow' } as WorkflowDsl, createdAt: '', updatedAt: '' },
          { id: 'custom', name: '我的工作流', workflow: { id: 'custom-workflow' } as WorkflowDsl, createdAt: '', updatedAt: '' },
        ],
      },
    );

    expect(result).toEqual({
      workflowIds: ['task-workflow', 'custom-workflow'],
      removedWorkflowIds: ['missing-workflow'],
    });
  });

  it('removes only AUTO profile references that no longer resolve', () => {
    const result = pruneMissingAutoAllowedProfileIds(
      ['profile-plan', 'missing-profile', ' profile-dev '],
      [
        { id: 'profile-plan', name: '规划', content: '', isBuiltIn: false },
        { id: 'profile-dev', name: '开发', content: '', isBuiltIn: false },
      ],
    );

    expect(result).toEqual({
      profileIds: ['profile-plan', 'profile-dev'],
      removedProfileIds: ['missing-profile'],
    });
  });

  it('returns a cleaned AUTO template config when its workflow or profile reference is missing', () => {
    const result = pruneMissingAutoConfigReferences(
      {
        agentType: 'claude-acp',
        allowedWorkflows: [{ workflowId: 'missing-workflow' }, { workflowId: 'task-workflow' }],
        allowedProfiles: ['missing-profile', 'profile-plan'],
      },
      {
        version: '0.1',
        lastUsedTemplateId: 'default',
        lastCreatedWorkflow: null,
        templates: [{ id: 'default', name: '默认完整工作流', isBuiltIn: true, workflow: { id: 'task-workflow' } as WorkflowDsl, createdAt: '', updatedAt: '' }],
      },
      [{ id: 'profile-plan', name: '规划', content: '', isBuiltIn: false }],
    );

    expect(result.removedWorkflowIds).toEqual(['missing-workflow']);
    expect(result.removedProfileIds).toEqual(['missing-profile']);
    expect(result.config.allowedWorkflows).toEqual([{ workflowId: 'task-workflow' }]);
    expect(result.config.allowedProfiles).toEqual(['profile-plan']);
  });

  it('renders the shared template action row in picker-save-name-save-as order', () => {
    const html = renderToStaticMarkup(
      React.createElement(TemplateActionRow, {
        label: 'AUTO 模板',
        picker: React.createElement('button', null, '不使用模板'),
        notice: '默认工作流不可覆盖，请另存为新的工作流。',
        saving: false,
        saveCurrentLabel: '保存修改',
        savingLabel: '保存中…',
        onSaveCurrent: () => undefined,
        name: '',
        namePlaceholder: '模板名称',
        onNameChange: () => undefined,
        saveAsLabel: '另存模板',
        onSaveAs: () => undefined,
      }),
    );

    expect(html).toContain('data-testid="template-action-row"');
    expect(html).toContain('data-testid="template-action-notice"');
    expect(html).toContain('role="status"');
    expect(html).toContain('默认工作流不可覆盖，请另存为新的工作流。');
    expect(html.indexOf('不使用模板')).toBeLessThan(html.indexOf('保存修改'));
    expect(html.indexOf('保存修改')).toBeLessThan(html.indexOf('模板名称'));
    expect(html.indexOf('模板名称')).toBeLessThan(html.indexOf('另存模板'));
    expect(html.match(/data-variant="default"/g)?.length).toBe(2);
  });

  it('describes the explicit apply payload as tab-scoped only', () => {
    // Compile-time shape: the apply payload is a discriminated union carrying
    // only the viewed tab's data; no project identity or run-mode carryover.
    const workflowPatch: ProjectRunModeDefault = { mode: 'workflow', workflowTemplateId: 'default' };
    const autoPatch: ProjectRunModeDefault = {
      mode: 'auto',
      autoConfig: createBlankAutoTemplateEditorState(),
    };
    const patchOf = (patch: ProjectRunModeDefault) => (patch.mode === 'workflow' ? patch.workflowTemplateId : patch.autoConfig.agentType);
    expect(patchOf(workflowPatch)).toBe('default');
    expect(patchOf(autoPatch)).toBe('');
  });

  it('shows built-in template display names for the picker', () => {
    const t = (key: string) => key;
    expect(workflowTemplateDisplayName({ id: 'default', name: 'x', isBuiltIn: true, createdAt: '', updatedAt: '' } as never, t))
      .toBe('taskList.create.defaultFullWorkflow');
  });
});
