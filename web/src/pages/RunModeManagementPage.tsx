import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, Bot, ChevronDown, CircleHelp, Hammer, Plus, Route, Trash2 } from 'lucide-react';
import type { AgentRegistryVm, AutoTemplate, AutoTemplateStore, ConversationAutoConfigVm, DynamicAgentRefDsl, DynamicControlDsl, ExecutionPlanSaveResultVm, RunModeManagementTab, WorkflowDsl, WorkflowModelBindings, WorkflowRepairTarget, WorkflowTemplate, WorkflowTemplateStore } from '../types';
import { deleteAutoTemplate as deleteAutoTemplateApi, deleteWorkflowTemplate, getAutoTemplates, replaceAutoTemplates, saveAutoTemplate, saveWorkflowTemplate, updateAutoTemplate, updateWorkflowTemplate } from '@/api';
import { Page, PageHeader } from '@/components/PageScaffold';
import {
  AcpModelThoughtSelects,
  acpShowsModelConfigSelect,
  rememberAcpModelBoundOverrides,
  switchAcpModelBoundOverrides,
  updateAcpConfigOptionOverride,
} from '@/components/acp/AcpModelThoughtSelects';
import { AcpSingleConfigMenu } from '@/components/acp/AcpSingleConfigMenu';
import { WorkflowEditor, activeWorkflowEditorDefinition, normalizeWorkflowSchemas, validateWorkflowForSave, type WorkflowEditorSessionDraft } from '@/components/WorkflowEditor';
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Separator } from '@/components/ui/separator';
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Textarea } from '@/components/ui/textarea';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { displayAppError } from '@/i18n';
import type { ProjectRunModeDefault } from '@/lib/conversation-run-mode-config';
import { pruneMissingAutoConfigReferences, pruneMissingAutoAllowedProfileIds, pruneMissingAutoAllowedWorkflowIds, selectableAgentOptions, selectableWorkflowOptions, validateAutoConfig } from '@/lib/run-mode-validation';
import { createBlankWorkflowDraft, hasWorkflowBindingDraftChanges, hasWorkflowDraftChanges, restoreBuiltInWorkflowDefinition, shouldShowDefaultWorkflowSaveAsNotice, workflowTemplateDisplayName, workflowTemplateSourceTag } from '@/lib/workflow-template';
import { cn } from '@/lib/utils';
import { AgentIdentityLabel } from '@/components/AgentIdentityLabel';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { useProbeSelectedAgent } from '@/hooks/useAgentHealth';
import { RunContextExecutionPlanController, type RunExecutionPlanDraft } from '@/components/conversation/RunContextExecutionPlanController';
import { useWorkflowProfileCatalog } from '@/lib/workflow-profile-catalog';

interface RunModeManagementPageProps {
  agentRegistry: AgentRegistryVm | null;
  workflowTemplates: WorkflowTemplateStore | null;
  repairTarget?: WorkflowRepairTarget | null;
  dependencyProjects?: import('@/types').ConversationWorkspaceVm[];
  /** 从外部请求在编辑器里打开某个模板（工作流预览的「查看工作流」）；同一个请求只处理一次。 */
  openTemplateId?: string;
  /**
   * 显式「设为此项目默认模式」：共享编辑器只发出当前页签的最小数据
   * （AUTO 校验后的配置 / 工作流已保存模板 id），目标项目的选择、与
   * 目标项目既有模式的合并和持久化都由外层 wrapper 拥有。缺省（无项目
   * 可写）时按钮禁用。
   */
  onRequestProjectDefault?: (patch: ProjectRunModeDefault, label: string) => void | Promise<void>;
  onWorkflowTemplatesChange?: (store: WorkflowTemplateStore) => void;
  /** Run context: the form feeds the execution-plan save bar only. */
  runContext?: { projectId: string; taskId: string; taskUuid: string; runId: string } | null;
  /** Run context only: a committed execution-plan save so the owner can refresh project-level run mode. */
  onExecutionPlanSaved?: (saved: ExecutionPlanSaveResultVm) => void;
  /** 对话式修改（方案 §5.9）：以既有模板发起 Forge 修改会话;缺省隐藏入口。 */
  onForgeTemplate?: (templateId: string, templateName: string, saveAsCopy: boolean) => void;
  /** Right-workspace tab: same form, without the standalone management page chrome. */
  embedded?: boolean;
  initialTab?: RunModeManagementTab;
  onViewedTabChange?: (tab: RunModeManagementTab) => void;
}

export function createBlankWorkflowTemplateEditorState() {
  const workflow = createBlankWorkflowDraft();
  return {
    templateId: null as string | null,
    workflow,
    saveName: '',
  };
}

export function RunModeTabsToolbar({
  mode,
  onModeChange,
  workflowLabel,
  autoLabel,
}: {
  mode: RunModeManagementTab;
  onModeChange: (mode: RunModeManagementTab) => void;
  workflowLabel: string;
  autoLabel: string;
}) {
  return (
    <div data-testid="run-mode-tabs-toolbar" className="flex flex-wrap items-center gap-3">
      <Tabs value={mode} onValueChange={(value) => onModeChange(value as RunModeManagementTab)}>
        <TabsList className="grid w-fit grid-cols-2">
          <TabsTrigger value="workflow">{workflowLabel}</TabsTrigger>
          <TabsTrigger value="auto">{autoLabel}</TabsTrigger>
        </TabsList>
      </Tabs>
    </div>
  );
}

export function TemplateActionRow({
  label,
  picker,
  auxiliaryAction,
  notice,
  showSaveCurrent = true,
  saveCurrentDisabled = false,
  saveAsDisabled = false,
  saving,
  saveCurrentLabel,
  savingLabel,
  onSaveCurrent,
  restoreAction,
  name,
  namePlaceholder,
  onNameChange,
  saveAsLabel,
  onSaveAs,
}: {
  label: ReactNode;
  picker: ReactNode;
  auxiliaryAction?: ReactNode;
  notice?: ReactNode;
  showSaveCurrent?: boolean;
  saveCurrentDisabled?: boolean;
  saveAsDisabled?: boolean;
  saving: boolean;
  saveCurrentLabel: string;
  savingLabel: string;
  onSaveCurrent: () => void;
  restoreAction?: ReactNode;
  name: string;
  namePlaceholder: string;
  onNameChange: (value: string) => void;
  saveAsLabel: string;
  onSaveAs: () => void;
}) {
  const readOnly = useReadOnlyExperience();
  return (
    <div data-testid="template-action-row" className="space-y-1.5">
      <div className="flex flex-wrap items-center gap-3">
        <span className="text-xs font-medium text-muted-foreground">{label}</span>
        {picker}
        {auxiliaryAction}
        {showSaveCurrent ? (
          <Button size="sm" disabled={readOnly || saving || saveCurrentDisabled} onClick={onSaveCurrent}>
            {saving ? savingLabel : saveCurrentLabel}
          </Button>
        ) : null}
        {restoreAction}
        <Input className="h-8 w-40" disabled={saving} value={name} placeholder={namePlaceholder} onChange={(event) => onNameChange(event.target.value)} />
        <Button size="sm" disabled={readOnly || !name.trim() || saving || saveAsDisabled} onClick={onSaveAs}>
          {saveAsLabel}
        </Button>
      </div>
      {notice ? (
        <p data-testid="template-action-notice" role="status" className="text-xs text-destructive">
          {notice}
        </p>
      ) : null}
    </div>
  );
}

const AUTO_TEMPLATE_STORAGE_KEY = 'gold-band-auto-mode-templates';

const DEFAULT_DYNAMIC_CONTROL: DynamicControlDsl = {
  maxDynamicNodes: 20,
  maxFanout: 5,
  maxDepth: 6,
  maxParallel: 3,
  maxGroupDepth: 1,
  maxWorkflowInvocations: 10,
  allowNestedDynamic: false,
};

export function createBlankAutoTemplateEditorState(): ConversationAutoConfigVm {
  return {
    agentStrategy: 'fixed',
    agentType: '',
    bootstrapAgentType: '',
    bootstrapModelId: '',
    permissionMode: '',
    bootstrapConfigOptions: {},
    acceptanceModelId: '',
    acceptanceConfigOptions: {},
    modelId: '',
    configOptions: {},
    availableAgents: [],
    routingPrompt: '',
    allowedWorkflows: [],
    allowedProfiles: [],
    control: { ...DEFAULT_DYNAMIC_CONTROL },
    activeTemplateId: '',
    activeTemplateName: '',
  };
}

/**
 * Browsing is view-only: tab switches, template browsing and template library
 * writes never persist a project default. The explicit apply emits a minimal
 * patch for the viewed tab; the wrapper merges it with the target project's
 * existing mode (preserving the other side and the target's globalGoal).
 */
export function projectDefaultApplyPayload(
  viewedTab: RunModeManagementTab,
  autoConfig: ConversationAutoConfigVm | null,
  workflowTemplateId: string | null,
): ProjectRunModeDefault {
  if (viewedTab === 'auto') {
    // Session-level globalGoal belongs to the run's execution plan, never to
    // the shared editor's apply payload.
    const { globalGoal: _globalGoal, ...templateConfig } = autoConfig ?? {};
    return { mode: 'auto', autoConfig: templateConfig as ConversationAutoConfigVm };
  }
  return { mode: 'workflow', workflowTemplateId: workflowTemplateId ?? '' };
}

export function workflowTemplateForApply(
  templates: readonly WorkflowTemplate[],
  templateId: string | null | undefined,
): WorkflowTemplate | null {
  if (!templateId) return null;
  return templates.find((template) => template.id === templateId) ?? null;
}

export function ApplyProjectDefaultBar({
  summaryText,
  applyLabel,
  pendingLabel,
  disabled,
  pending,
  onApply,
}: {
  summaryText?: ReactNode;
  applyLabel: string;
  pendingLabel: string;
  disabled: boolean;
  pending: boolean;
  onApply: () => void;
}) {
  return (
    <div data-apply-project-default-bar="true" className="flex flex-wrap items-center gap-2">
      {summaryText ? <span data-project-default-summary="true" className="text-xs text-muted-foreground">{summaryText}</span> : null}
      <Button
        type="button"
        size="sm"
        data-apply-project-default="true"
        disabled={disabled || pending}
        onClick={onApply}
      >
        {pending ? pendingLabel : applyLabel}
      </Button>
    </div>
  );
}

export function autoNoticeAutoDismiss(tone: 'success' | 'error' | 'warning'): boolean {
  return tone !== 'error';
}

export function autoNoticeDismissDelay(tone: 'success' | 'error' | 'warning'): number {
  return tone === 'warning' ? 5000 : 3000;
}

export function findSavedWorkflowTemplate(store: WorkflowTemplateStore, name: string): WorkflowTemplate | null {
  return store.templates.find((template) => template.name === name) ?? null;
}

export const templatePickerSavedListClass = 'max-h-64 overflow-auto p-1';

export function isNoAutoTemplateSelected(activeTemplateId: string | null | undefined, isDraft: boolean): boolean {
  return !activeTemplateId && !isDraft;
}

/**
 * Dirty-state snapshots for the unsaved-changes guard. Comparisons run only in
 * user event handlers (transition points), never per render, so no full DSL
 * stringify lands on the render path. AUTO draft fields are captured once at
 * load/apply time; the workflow side reuses the existing draft-change helpers.
 */
export type AutoDraftSnapshot = {
  agentStrategy: 'fixed' | 'dynamic';
  agent: string;
  bootstrapAgent: string;
  bootstrapModel: string;
  permissionMode: string;
  autoAccept: boolean;
  bootstrapConfigOptions: Record<string, string>;
  bootstrapModelBoundOverrides: Record<string, Record<string, string>>;
  acceptanceModel: string;
  acceptanceConfigOptions: Record<string, string>;
  acceptanceModelBoundOverrides: Record<string, Record<string, string>>;
  model: string;
  configOptions: Record<string, string>;
  modelBoundOverrides: Record<string, Record<string, string>>;
  availableAgents: DynamicAgentRefDsl[];
  routingPrompt: string;
  allowedWorkflowIds: string[];
  allowedProfiles: string[];
  control: DynamicControlDsl;
  activeTemplateId: string;
  templateName: string;
  isAutoTemplateDraft: boolean;
};

function jsonStable(value: unknown): string {
  // Stable enough for guard comparisons: field order is fixed by construction.
  try {
    return JSON.stringify(value ?? null) ?? 'null';
  } catch {
    return 'unserializable';
  }
}

export function autoDraftSnapshotIsDirty(baseline: AutoDraftSnapshot | null, current: AutoDraftSnapshot): boolean {
  if (!baseline) return false;
  const keys = Object.keys(baseline) as Array<keyof AutoDraftSnapshot>;
  return keys.some((key) => jsonStable(baseline[key]) !== jsonStable(current[key]));
}

export function RunModeManagementPage({
  agentRegistry,
  workflowTemplates,
  repairTarget = null,
  dependencyProjects,
  openTemplateId,
  onRequestProjectDefault,
  onWorkflowTemplatesChange,
  runContext = null,
  onExecutionPlanSaved,
  onForgeTemplate,
  embedded = false,
  initialTab,
  onViewedTabChange,
}: RunModeManagementPageProps) {
  const readOnly = useReadOnlyExperience();
  const { t } = useTranslation();
  // The viewed tab starts from the caller's intent (route / deep link); the
  // shared editor is project-independent, so the saved project mode is no
  // longer an input for it.
  const [mode, setMode] = useState<RunModeManagementTab>(initialTab ?? 'workflow');
  useEffect(() => { onViewedTabChange?.(mode); }, [mode, onViewedTabChange]);
  const [agentStrategy, setAgentStrategy] = useState<'fixed' | 'dynamic'>('fixed');
  const [agent, setAgent] = useState('');
  const [bootstrapAgent, setBootstrapAgent] = useState('');
  const [bootstrapModel, setBootstrapModel] = useState('');
  const [permissionMode, setPermissionMode] = useState('');
  const [autoAccept, setAutoAccept] = useState(false);
  const [bootstrapConfigOptions, setBootstrapConfigOptions] = useState<Record<string, string>>({});
  const [bootstrapModelBoundOverrides, setBootstrapModelBoundOverrides] = useState<Record<string, Record<string, string>>>({});
  const [acceptanceModel, setAcceptanceModel] = useState('');
  const [acceptanceConfigOptions, setAcceptanceConfigOptions] = useState<Record<string, string>>({});
  const [acceptanceModelBoundOverrides, setAcceptanceModelBoundOverrides] = useState<Record<string, Record<string, string>>>({});
  const [model, setModel] = useState('');
  const [configOptions, setConfigOptions] = useState<Record<string, string>>({});
  const [modelBoundOverrides, setModelBoundOverrides] = useState<Record<string, Record<string, string>>>({});
  const [availableAgents, setAvailableAgents] = useState<DynamicAgentRefDsl[]>([]);
  const [routingPrompt, setRoutingPrompt] = useState('');
  const [allowedWorkflowIds, setAllowedWorkflowIds] = useState<string[]>([]);
  const [allowedProfiles, setAllowedProfiles] = useState<string[]>([]);
  const [control, setControl] = useState<DynamicControlDsl>({ ...DEFAULT_DYNAMIC_CONTROL });
  const profileCatalog = useWorkflowProfileCatalog();
  const profiles = profileCatalog.profiles;
  const [autoTemplateLibrary, setTemplates] = useState<AutoTemplate[] | null>(null);
  const templates = autoTemplateLibrary ?? [];
  const [templateName, setTemplateName] = useState('');
  const [activeTemplateId, setActiveTemplateId] = useState('');
  const [isAutoTemplateDraft, setIsAutoTemplateDraft] = useState(false);
  const [autoNotice, setAutoNotice] = useState<{ tone: 'success' | 'error' | 'warning'; message: string } | null>(null);
  const [autoSaving, setAutoSaving] = useState(false);
  const [autoTemplatePickerOpen, setAutoTemplatePickerOpen] = useState(false);
  const autoNoticeTimerRef = useRef<ReturnType<typeof setTimeout> | null>( null);
  // Run context only: session fields (globalGoal) belong to the run's
  // execution plan and round-trip through the controller-applied draft.
  const runSessionConfigRef = useRef<ConversationAutoConfigVm | null>(null);

  // Workflow template editor state
  const [wfEditTemplateId, setWfEditTemplateId] = useState<string | null>(null);
  const workflowEditorSession = useRef<WorkflowEditorSessionDraft | null>(null);
  const [wfEditWorkflow, setWfEditWorkflow] = useState<WorkflowDsl | null>(null);
  const [wfEditModelBindings, setWfEditModelBindings] = useState<WorkflowModelBindings>({ definitionRevision: '', bindingRevision: 0, bindings: [] });
  const [wfTemplatePickerOpen, setWfTemplatePickerOpen] = useState(false);
  const [wfSaveName, setWfSaveName] = useState('');
  const [wfDeleteTarget, setWfDeleteTarget] = useState<WorkflowTemplate | null>(null);
  const [wfLastUsedHintDismissed, setWfLastUsedHintDismissed] = useState(false);
  const [wfSaving, setWfSaving] = useState(false);
  const [wfNotice, setWfNotice] = useState<string | null>(null);
  const [wfError, setWfError] = useState<string | null>(null);
  const [wfTemplateStore, setWfTemplateStore] = useState<WorkflowTemplateStore | null>(workflowTemplates);
  const wfEditorInitialized = useRef(false);
  const prunedAutoConfigRef = useRef<string | null>(null);
  const prunedAutoTemplateRef = useRef<string | null>(null);
  const handledRepairTargetRef = useRef<WorkflowRepairTarget | null>(null);
  // Unsaved-changes guard: the AUTO baseline is captured only at transitions
  // (load / apply template / save / discard), so edits never stringify per render.
  const autoDraftBaselineRef = useRef<AutoDraftSnapshot | null>(null);
  const [pendingDiscard, setPendingDiscard] = useState<{ intent: () => void } | null>(null);

  const captureAutoDraftSnapshot = (): AutoDraftSnapshot => ({
    agentStrategy,
    agent,
    bootstrapAgent,
    bootstrapModel,
    permissionMode,
    autoAccept,
    bootstrapConfigOptions,
    bootstrapModelBoundOverrides,
    acceptanceModel,
    acceptanceConfigOptions,
    acceptanceModelBoundOverrides,
    model,
    configOptions,
    modelBoundOverrides,
    availableAgents,
    routingPrompt,
    allowedWorkflowIds,
    allowedProfiles,
    control,
    activeTemplateId,
    templateName,
    isAutoTemplateDraft,
  });

  // Dirty checks run in event handlers only (transition points), never on the
  // render path. The workflow side reuses the existing draft-change helpers
  // plus the live editor session: raw uncommitted JSON text counts as edits.
  const autoDraftDirty = () => autoDraftSnapshotIsDirty(autoDraftBaselineRef.current, captureAutoDraftSnapshot());
  const wfDraftDirty = () => {
    if (!wfEditTemplateId && wfEditWorkflow) return true; // a blank unsaved draft
    if (wfSaveName.trim().length > 0) return true; // an unsaved save-as name
    const template = effectiveWorkflowTemplates?.templates.find((tpl) => tpl.id === wfEditTemplateId) ?? null;
    if (hasWorkflowDraftChanges(wfEditWorkflow, template?.workflow)) return true;
    if (hasWorkflowBindingDraftChanges(wfEditModelBindings, template?.modelBindings)) return true;
    // The editor session also holds uncommitted JSON text not yet published
    // through the debounced onChange (e.g. mid-edit in the JSON tab).
    const session = workflowEditorSession.current;
    if (session && wfEditWorkflow && session.workflow !== wfEditWorkflow
      && hasWorkflowDraftChanges(session.workflow, normalizeWorkflowSchemas(wfEditWorkflow))) return true;
    if (session && session.tab === 'json' && session.jsonDraft !== JSON.stringify(session.workflow, null, 2)) return true;
    return false;
  };

  // Guards a transition that would replace current unsaved edits. Nothing dirty
  // (or the user confirms) lets the intent run; otherwise the discard dialog
  // defers it until an explicit decision.
  const guardTransition = (intent: () => void, scope: 'tab' | 'page' = 'tab') => {
    const guardMode = mode;
    if (scope === 'page' ? autoDraftDirty() || wfDraftDirty() : guardMode === 'auto' ? autoDraftDirty() : wfDraftDirty()) {
      setPendingDiscard({ intent });
      return;
    }
    intent();
  };

  const confirmPendingDiscard = () => {
    const intent = pendingDiscard?.intent;
    setPendingDiscard(null);
    if (!intent) return;
    intent();
  };

  const cancelPendingDiscard = () => {
    setPendingDiscard(null);
  };

  // Recapture: after a reset point (load / apply / discard) the baseline ref is
  // null; the first render that lands snapshots the then-current clean state.
  useEffect(() => {
    if (autoDraftBaselineRef.current === null) {
      autoDraftBaselineRef.current = captureAutoDraftSnapshot();
    }
  });

  useEffect(() => {
    setWfTemplateStore(workflowTemplates);
  }, [workflowTemplates]);

  const agentOptions = useMemo(() => selectableAgentOptions(agentRegistry, t), [agentRegistry, t]);
  const agents = useMemo(() => agentOptions.filter((item) => item.selectable).map((item) => item.agent), [agentOptions]);
  const effectiveWorkflowTemplates = wfTemplateStore ?? workflowTemplates;
  const workflowTemplateList = effectiveWorkflowTemplates?.templates ?? [];
  const workflowOptions = useMemo(() => selectableWorkflowOptions(effectiveWorkflowTemplates, t), [effectiveWorkflowTemplates, t]);
  const selectedAgent = agents.find((a) => a.agentType === agent) ?? null;
  const fixedModels = selectedAgent?.supportedModels ?? [];
  const selectedBootstrapAgent = agents.find((a) => a.agentType === bootstrapAgent) ?? null;
  const bootstrapModels = selectedBootstrapAgent?.supportedModels ?? [];
  const availableAgentMap = useMemo(() => new Map(availableAgents.map((item) => [item.provider, item])), [availableAgents]);
  const acceptanceModels = bootstrapModels;

  function showAutoNotice(notice: { tone: 'success' | 'error' | 'warning'; message: string }) {
    if (autoNoticeTimerRef.current) {
      clearTimeout(autoNoticeTimerRef.current);
      autoNoticeTimerRef.current = null;
    }
    setAutoNotice(notice);
    if (autoNoticeAutoDismiss(notice.tone)) {
      autoNoticeTimerRef.current = setTimeout(() => {
        setAutoNotice(null);
        autoNoticeTimerRef.current = null;
      }, autoNoticeDismissDelay(notice.tone));
    }
  }

  useEffect(() => {
    return () => {
      if (autoNoticeTimerRef.current) {
        clearTimeout(autoNoticeTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    const config = runSessionConfigRef.current;
    if (!config || profileCatalog.status !== 'ready' || !effectiveWorkflowTemplates) return;

    const currentWorkflowIds = (config.allowedWorkflows ?? []).map((item) => item.workflowId);
    const currentProfileIds = config.allowedProfiles ?? [];
    const prunedWorkflows = pruneMissingAutoAllowedWorkflowIds(currentWorkflowIds, effectiveWorkflowTemplates);
    const prunedProfiles = pruneMissingAutoAllowedProfileIds(currentProfileIds, profiles);
    const removedCount = prunedWorkflows.removedWorkflowIds.length + prunedProfiles.removedProfileIds.length;
    if (removedCount === 0) {
      prunedAutoConfigRef.current = null;
      return;
    }

    const pruneKey = `${currentWorkflowIds.join('\u0000')}:${currentProfileIds.join('\u0000')}`;
    if (prunedAutoConfigRef.current === pruneKey) return;
    prunedAutoConfigRef.current = pruneKey;

    // Browsing is view-only: dead references are pruned from the local form so
    // the explicit apply validates a usable config, but viewing must not write
    // any shared template.
    setAllowedWorkflowIds(prunedWorkflows.workflowIds);
    setAllowedProfiles(prunedProfiles.profileIds);
    showAutoNotice({
      tone: 'warning',
      message: t('runMode.invalidAutoReferencesRemoved', {
        workflows: prunedWorkflows.removedWorkflowIds.length,
        profiles: prunedProfiles.removedProfileIds.length,
      }),
    });
  }, [effectiveWorkflowTemplates, profileCatalog.status, profiles, t]);

  useEffect(() => {
    const currentActiveTemplateId = activeTemplateId.trim();
    if (profileCatalog.status !== 'ready' || !effectiveWorkflowTemplates || !currentActiveTemplateId) return;
    const activeTemplate = templates.find((template) => template.id === currentActiveTemplateId);
    if (!activeTemplate) return;

    const normalized = pruneMissingAutoConfigReferences(activeTemplate.config, effectiveWorkflowTemplates, profiles);
    if (normalized.removedWorkflowIds.length === 0 && normalized.removedProfileIds.length === 0) {
      prunedAutoTemplateRef.current = null;
      return;
    }

    const pruneKey = `${activeTemplate.id}:${JSON.stringify(activeTemplate.config.allowedWorkflows ?? [])}:${JSON.stringify(activeTemplate.config.allowedProfiles ?? [])}`;
    if (prunedAutoTemplateRef.current === pruneKey) return;
    prunedAutoTemplateRef.current = pruneKey;

    // Same view-only rule for the loaded AUTO template: the warning explains
    // what can no longer resolve; the shared template is never silently
    // rewritten just because the user viewed it.
    showAutoNotice({
      tone: 'warning',
      message: t('runMode.invalidAutoTemplateReferencesRemoved', {
        workflows: normalized.removedWorkflowIds.length,
        profiles: normalized.removedProfileIds.length,
      }),
    });
  }, [effectiveWorkflowTemplates, profileCatalog.status, profiles, activeTemplateId, templates]);

  // AUTO template catalog: user-level library for the shared editor. It is
  // loaded lazily on the first AUTO view (never inside a run context, whose
  // form is owned by the execution plan) and never re-fetched across tab
  // switches afterwards.
  const autoTemplateRequest = useRef<Promise<AutoTemplateStore> | null>(null);
  useEffect(() => {
    if (runContext || mode !== 'auto' || autoTemplateLibrary !== null) return;
    let current = true;
    // Reattach to the same first read if the tab was hidden before it settled.
    const request = autoTemplateRequest.current ??= getAutoTemplates().then(async (store) => {
      const legacyTemplates = readOnly ? [] : loadLegacyAutoTemplates();
      if (store.templates.length || !legacyTemplates.length) return store;
      const migrated = await replaceAutoTemplates(legacyTemplates);
      clearLegacyAutoTemplates();
      return migrated;
    });
    request.then((store) => {
      if (current) setTemplates(store.templates);
    }, (error) => {
      if (current) {
        autoTemplateRequest.current = null;
        setAutoNotice({ tone: 'error', message: displayAppError(t, error) });
      }
    });
    return () => { current = false; };
  }, [mode, autoTemplateLibrary, readOnly, runContext, t]);

  const sessionFields = (): Pick<ConversationAutoConfigVm, 'globalGoal'> => ({
    // Run context: the run's execution plan owns the session-level goal; it is
    // preserved from the draft the controller last applied. The shared editor
    // never carries a project globalGoal in its emitted payload.
    globalGoal: runSessionConfigRef.current?.globalGoal || undefined,
  });

  const buildAutoConfig = (templatePatch: Partial<ConversationAutoConfigVm> = {}, includeSessionFields = true): ConversationAutoConfigVm => {
    const preservedSessionFields = includeSessionFields ? sessionFields() : {};
    if (agentStrategy === 'dynamic') {
      return {
        agentStrategy: 'dynamic',
        agentType: bootstrapAgent || agent,
        bootstrapAgentType: bootstrapAgent || agent,
        bootstrapModelId: bootstrapModel || undefined,
        permissionMode: permissionMode || undefined,
        autoAccept: autoAccept || undefined,
        bootstrapConfigOptions,
        bootstrapModelBoundOverrides,
        acceptanceModelId: acceptanceModel || undefined,
        acceptanceConfigOptions,
        acceptanceModelBoundOverrides,
        availableAgents,
        routingPrompt: routingPrompt.trim() || undefined,
        allowedWorkflows: allowedWorkflowIds.map((workflowId) => ({ workflowId })),
        allowedProfiles,
        control,
        activeTemplateId: runContext ? undefined : (activeTemplateId || undefined),
        activeTemplateName: runContext ? undefined : (templateName.trim() || undefined),
        ...preservedSessionFields,
        ...templatePatch,
      };
    }
    return {
      agentStrategy: 'fixed',
      agentType: agent,
      modelId: model || undefined,
      permissionMode: permissionMode || undefined,
      autoAccept: autoAccept || undefined,
      configOptions,
      modelBoundOverrides,
      allowedWorkflows: allowedWorkflowIds.map((workflowId) => ({ workflowId })),
      allowedProfiles,
      control,
      activeTemplateId: runContext ? undefined : (activeTemplateId || undefined),
      activeTemplateName: runContext ? undefined : (templateName.trim() || undefined),
      ...preservedSessionFields,
      ...templatePatch,
    };
  };

  // Tab navigation only changes the view. Both drafts stay attached to the page.
  const changeMode = (nextMode: RunModeManagementTab) => setMode(nextMode);

  const applyAutoConfig = (config: ConversationAutoConfigVm) => {
    runSessionConfigRef.current = config;
    setAgentStrategy(config.agentStrategy ?? 'fixed');
    setAgent(config.agentType ?? '');
    setBootstrapAgent(config.bootstrapAgentType ?? config.agentType ?? '');
    setBootstrapModel(config.bootstrapModelId ?? '');
    setPermissionMode(config.permissionMode ?? '');
    setAutoAccept(Boolean(config.autoAccept));
    setBootstrapConfigOptions(config.bootstrapConfigOptions ?? {});
    setBootstrapModelBoundOverrides(config.bootstrapModelBoundOverrides ?? {});
    setAcceptanceModel(config.acceptanceModelId ?? '');
    setAcceptanceConfigOptions(config.acceptanceConfigOptions ?? {});
    setAcceptanceModelBoundOverrides(config.acceptanceModelBoundOverrides ?? {});
    setModel(config.modelId ?? '');
    setConfigOptions(config.configOptions ?? {});
    setModelBoundOverrides(config.modelBoundOverrides ?? {});
    setAvailableAgents(config.availableAgents ?? []);
    setRoutingPrompt(config.routingPrompt ?? '');
    setAllowedWorkflowIds((config.allowedWorkflows ?? []).map((item) => item.workflowId));
    setAllowedProfiles(config.allowedProfiles ?? []);
    setControl({ ...DEFAULT_DYNAMIC_CONTROL, ...(config.control ?? {}) });
    setActiveTemplateId(config.activeTemplateId ?? '');
    setTemplateName(config.activeTemplateName ?? '');
  };

  const selectAutoTemplate = (templateId: string) => {
    if (autoNoticeTimerRef.current) {
      clearTimeout(autoNoticeTimerRef.current);
      autoNoticeTimerRef.current = null;
    }
    setAutoNotice(null);
    if (templateId === '__none__') {
      guardTransition(() => {
        setActiveTemplateId('');
        setTemplateName('');
        setIsAutoTemplateDraft(false);
        autoDraftBaselineRef.current = null;
        setAutoTemplatePickerOpen(false);
      });
      return;
    }
    const template = templates.find((item) => item.id === templateId);
    if (!template) return;
    guardTransition(() => {
      const config = {
        ...template.config,
        activeTemplateId: template.id,
        activeTemplateName: template.name,
        ...sessionFields(),
      };
      applyAutoConfig(config);
      setIsAutoTemplateDraft(false);
      autoDraftBaselineRef.current = null;
      setAutoTemplatePickerOpen(false);
    });
  };

  const deleteAutoTemplate = async (templateId: string) => {
    if (readOnly) return;
    const nextStore = await deleteAutoTemplateApi(templateId);
    setTemplates(nextStore.templates);
    if (activeTemplateId === templateId) {
      // Deleting the bound template only unbinds the form; the drafts stay as
      // the user's current editing state.
      setActiveTemplateId('');
      setTemplateName('');
      setIsAutoTemplateDraft(false);
    }
    showAutoNotice({ tone: 'success', message: t('runMode.autoTemplateDeleted') });
  };

  const startAutoTemplate = () => {
    guardTransition(() => {
      applyAutoConfig(createBlankAutoTemplateEditorState());
      setIsAutoTemplateDraft(true);
      autoDraftBaselineRef.current = null;
      setAutoTemplatePickerOpen(false);
      setAutoNotice(null);
    });
  };

  const lastUsedTemplateId = effectiveWorkflowTemplates?.lastUsedTemplateId;
  const bindWorkflowTemplate = useCallback((template: WorkflowTemplate) => {
    workflowEditorSession.current = null;
    setWfEditTemplateId(template.id);
    setWfEditWorkflow(template.workflow);
    setWfEditModelBindings(template.modelBindings);
    setWfSaveName('');
    setWfLastUsedHintDismissed(template.id === lastUsedTemplateId);
    setWfNotice(null);
    setWfError(null);
  }, [lastUsedTemplateId]);

  const handledOpenRequestRef = useRef<string | null>(null);
  useEffect(() => {
    // Resolve one selection per entry: a repair locator outranks a generic
    // template link, and both outrank the library's last-used default.
    const previousRepair = handledRepairTargetRef.current;
    const repair = repairTarget && (previousRepair?.workflowTemplateId !== repairTarget.workflowTemplateId
      || previousRepair.nodeId !== repairTarget.nodeId || previousRepair.projectId !== repairTarget.projectId
      || previousRepair.dependencyId !== repairTarget.dependencyId)
      ? workflowTemplateList.find(item => item.id === repairTarget.workflowTemplateId
        && item.workflow.nodes.some(node => node.id === repairTarget.nodeId)) : null;
    const open = openTemplateId && handledOpenRequestRef.current !== openTemplateId
      ? workflowTemplateList.find(item => item.id === openTemplateId) : null;
    if (repair || open) {
      if (repair) handledRepairTargetRef.current = repairTarget;
      handledOpenRequestRef.current = openTemplateId ?? null;
      wfEditorInitialized.current = true;
      setMode('workflow');
      bindWorkflowTemplate((repair ?? open)!);
    } else if (!wfEditorInitialized.current && mode === 'workflow' && workflowTemplateList.length) {
      wfEditorInitialized.current = true;
      bindWorkflowTemplate(workflowTemplateList.find(item => item.id === lastUsedTemplateId) ?? workflowTemplateList[0]);
    }
  }, [repairTarget, openTemplateId, workflowTemplateList, mode, lastUsedTemplateId, bindWorkflowTemplate]);

  const selectWfTemplate = (templateId: string) => {
    const found = workflowTemplateList.find(template => template.id === templateId);
    if (found) guardTransition(() => bindWorkflowTemplate(found));
  };

  const startWfBlank = () => {
    guardTransition(() => {
      const draft = createBlankWorkflowTemplateEditorState();
      setWfEditTemplateId(draft.templateId);
      setWfEditWorkflow(draft.workflow);
      setWfEditModelBindings({ definitionRevision: '', bindingRevision: 0, bindings: [] });
      setWfSaveName(draft.saveName);
      setWfTemplatePickerOpen(false);
      setWfNotice(null);
      setWfError(null);
    });
  };

  const selectedWfTemplate = effectiveWorkflowTemplates?.templates.find((t) => t.id === wfEditTemplateId) ?? null;
  const wfTemplateLabel = selectedWfTemplate ? workflowTemplateDisplayName(selectedWfTemplate, t) : (wfEditWorkflow ? t('taskList.create.unsavedWorkflowTemplate') : t('taskList.create.workflowTemplatePlaceholder'));
  const wfDefinitionChanged = hasWorkflowDraftChanges(wfEditWorkflow, selectedWfTemplate?.workflow);
  const wfBindingsChanged = hasWorkflowBindingDraftChanges(wfEditModelBindings, selectedWfTemplate?.modelBindings);
  // Applying uses the saved template, not the unsaved editor draft. While the
  // draft has unsaved edits the apply stays disabled so a half-edited (possibly
  // unusable) workflow is never silently made a project default.
  const wfApplyDraftDirty = wfDefinitionChanged || wfBindingsChanged || !wfEditTemplateId || Boolean(wfSaveName.trim());
  const canUpdateWfTemplate = Boolean(wfEditTemplateId) && (!selectedWfTemplate?.isBuiltIn || !wfDefinitionChanged);
  const wfSaveCurrentDisabled = !canUpdateWfTemplate || (!wfDefinitionChanged && !wfBindingsChanged);
  const showDefaultWorkflowSaveAsNotice = shouldShowDefaultWorkflowSaveAsNotice(
    selectedWfTemplate,
    wfEditWorkflow,
    selectedWfTemplate?.workflow,
  );
  const lastUsedWfTemplate = effectiveWorkflowTemplates?.templates.find((t) => t.id === effectiveWorkflowTemplates?.lastUsedTemplateId) ?? null;
  const showWfLastUsedHint = Boolean(lastUsedWfTemplate && wfEditTemplateId !== lastUsedWfTemplate.id && !wfLastUsedHintDismissed);

  // Validate workflow before saving template
  const applyWorkflowTemplateStore = (store: WorkflowTemplateStore) => {
    setWfTemplateStore(store);
    onWorkflowTemplatesChange?.(store);
  };

  const validateWfForTemplate = (workflow: WorkflowDsl, validateTemplateDuplicateId = true, validateModelBindings = false): WorkflowDsl | null => {
    // The template toolbar is outside the editor. Its debounced onChange only publishes
    // valid definitions, not necessarily the JSON the user is about to submit.
    const snapshot = workflowEditorSession.current;
    const submitted = snapshot ? activeWorkflowEditorDefinition(snapshot) : workflow;
    if (!submitted) { setWfError(t('workflowEditor.outputSchemaInvalid')); return null; }
    const supportedAgents = agents.filter((agent) => agent.diagnostic?.available === true);
    const validation = validateWorkflowForSave(submitted, profileCatalog, supportedAgents, t, effectiveWorkflowTemplates ?? null, wfEditTemplateId, selectedWfTemplate ? workflowTemplateDisplayName(selectedWfTemplate, t) : null, validateTemplateDuplicateId, wfEditModelBindings, validateModelBindings);
    if (!validation.valid) {
      setWfError(validation.issues.map((issue) => issue.message).join('\n'));
      return null;
    }
    setWfError(null);
    return validation.sanitizedWorkflow;
  };

  const saveWfAsNew = async () => {
    if (readOnly) return;
    if (!wfEditWorkflow) {
      setWfError(t('taskList.create.noWorkflowTemplate'));
      return;
    }
    if (!wfSaveName.trim()) {
      setWfError(t('runMode.validationTemplateNameRequired'));
      return;
    }
    if (workflowTemplateList.some((template) => template.name.trim() === wfSaveName.trim())) {
      setWfError(t('runMode.validationTemplateNameDuplicated', { name: wfSaveName.trim() }));
      return;
    }
    const validated = validateWfForTemplate(wfEditWorkflow, false, false);
    if (!validated) return;
    setWfSaving(true);
    try {
      const nextStore = await saveWorkflowTemplate(wfSaveName.trim(), validated, wfEditModelBindings);
      const selected = findSavedWorkflowTemplate(nextStore, wfSaveName.trim());
      if (!selected) {
        throw new Error('Saved workflow template was not returned by the template store.');
      }
      setWfEditTemplateId(selected.id);
      setWfEditWorkflow(selected.workflow);
      setWfEditModelBindings(selected.modelBindings);
      // Saving a shared template updates the user-level library only; it must
      // not switch the project default mode.
      applyWorkflowTemplateStore(nextStore);
      setWfSaveName('');
      setWfNotice(t('taskList.create.workflowTemplateSaved'));
      setTimeout(() => setWfNotice(null), 3000);
    } catch (error) {
      setWfError(displayAppError(t, error));
    } finally {
      setWfSaving(false);
    }
  };

  const saveWfCurrent = async () => {
    if (readOnly) return;
    if (!wfEditWorkflow || !canUpdateWfTemplate) return;
    const validated = validateWfForTemplate(wfEditWorkflow, true, selectedWfTemplate?.isBuiltIn === true);
    if (!validated) return;
    setWfSaving(true);
    try {
      const nextStore = await updateWorkflowTemplate(wfEditTemplateId!, validated, wfEditModelBindings);
      const selected = nextStore.templates.find((t) => t.id === wfEditTemplateId) ?? null;
      applyWorkflowTemplateStore(nextStore);
      setWfEditWorkflow(selected?.workflow ?? wfEditWorkflow);
      if (selected) setWfEditModelBindings(selected.modelBindings);
      setWfNotice(t('taskList.create.workflowTemplateUpdated'));
      setTimeout(() => setWfNotice(null), 3000);
    } catch (error) {
      setWfError(displayAppError(t, error));
    } finally {
      setWfSaving(false);
    }
  };

  const restoreWfDefinition = () => {
    if (!selectedWfTemplate?.isBuiltIn) return;
    const restored = restoreBuiltInWorkflowDefinition(selectedWfTemplate.workflow, wfEditModelBindings);
    setWfEditWorkflow(restored.workflow);
    setWfEditModelBindings(restored.modelBindings);
    setWfError(null);
    setWfNotice(null);
  };

  const deleteWfTemplate = async () => {
    if (readOnly) return;
    if (!wfDeleteTarget || wfDeleteTarget.isBuiltIn) return;
    setWfSaving(true);
    try {
      const nextStore = await deleteWorkflowTemplate(wfDeleteTarget.id);
      applyWorkflowTemplateStore(nextStore);
      const nextSelected = wfEditTemplateId === wfDeleteTarget.id
        ? nextStore.templates[0] ?? null
        : nextStore.templates.find((t) => t.id === wfEditTemplateId) ?? nextStore.templates[0] ?? null;
      setWfEditTemplateId(nextSelected?.id ?? null);
      setWfEditWorkflow(nextSelected?.workflow ?? null);
      setWfEditModelBindings(nextSelected?.modelBindings ?? { definitionRevision: '', bindingRevision: 0, bindings: [] });
      setWfDeleteTarget(null);
      setWfSaveName('');
      setWfNotice(t('taskList.create.workflowTemplateDeleted'));
      setTimeout(() => setWfNotice(null), 3000);
    } catch {
      // Error surfaced by caller
    } finally {
      setWfSaving(false);
    }
  };

  const saveAsTemplate = async () => {
    if (readOnly) return;
    const name = templateName.trim();
    if (!name) {
      showAutoNotice({ tone: 'error', message: t('runMode.validationTemplateNameRequired') });
      return;
    }
    if (templates.some((item) => item.name.trim() === name)) {
      showAutoNotice({ tone: 'error', message: t('runMode.validationTemplateNameDuplicated', { name }) });
      return;
    }
    const templateConfig = buildAutoConfig({ activeTemplateId: undefined, activeTemplateName: name }, false);
    const issues = validateAutoConfig(templateConfig, agentRegistry, effectiveWorkflowTemplates, t);
    if (issues.length > 0) {
      showAutoNotice({ tone: 'error', message: issues.join('\n') });
      return;
    }
    setAutoSaving(true);
    try {
      const nextStore = await saveAutoTemplate(name, templateConfig);
      const savedTemplate = nextStore.templates.find((item) => item.name === name) ?? nextStore.templates.at(-1);
      setTemplates(nextStore.templates);
      setActiveTemplateId(savedTemplate?.id ?? '');
      setTemplateName(savedTemplate?.name ?? name);
      setIsAutoTemplateDraft(false);
      // Saved state is clean: recapture the guard baseline after the flush.
      autoDraftBaselineRef.current = null;
      // Template library write only: saving a shared AUTO template never
      // switches the project default mode.
      showAutoNotice({ tone: 'success', message: t('runMode.autoTemplateSaved') });
    } catch (error) {
      showAutoNotice({ tone: 'error', message: displayAppError(t, error) });
    } finally {
      setAutoSaving(false);
    }
  };

  const saveCurrentTemplate = async () => {
    if (readOnly) return;
    // Without a bound template there is nothing to update: “保存修改” updates
    // the user-level template library only. Persisting the AUTO parameters as
    // the project default is the explicit apply action's job.
    if (!activeTemplateId) return;

    const name = templateName.trim() || templates.find((item) => item.id === activeTemplateId)?.name || t('runMode.autoTemplateFallbackName');
    if (templates.some((item) => item.id !== activeTemplateId && item.name.trim() === name)) {
      showAutoNotice({ tone: 'error', message: t('runMode.validationTemplateNameDuplicated', { name }) });
      return;
    }
    const templateConfig = buildAutoConfig({ activeTemplateId, activeTemplateName: name }, false);
    const issues = validateAutoConfig(templateConfig, agentRegistry, effectiveWorkflowTemplates, t);
    if (issues.length > 0) {
      showAutoNotice({ tone: 'error', message: issues.join('\n') });
      return;
    }
    setAutoSaving(true);
    try {
      const nextStore = await updateAutoTemplate(activeTemplateId, name, templateConfig);
      setTemplates(nextStore.templates);
      setTemplateName(name);
      // Saved state is clean: recapture the guard baseline after the flush.
      autoDraftBaselineRef.current = null;
      showAutoNotice({ tone: 'success', message: t('runMode.autoTemplateSaved') });
    } catch (error) {
      showAutoNotice({ tone: 'error', message: displayAppError(t, error) });
    } finally {
      setAutoSaving(false);
    }
  };

  const applyProjectDefault = async () => {
    if (readOnly || runContext || !onRequestProjectDefault) return;
    if (mode === 'auto') {
      const label = t('runMode.autoSection');
      const config = buildAutoConfig();
      const issues = validateAutoConfig(config, agentRegistry, effectiveWorkflowTemplates, t);
      if (issues.length > 0) {
        showAutoNotice({ tone: 'error', message: issues.join('\n') });
        return;
      }
      setAutoNotice(null);
      setAutoSaving(true);
      try {
        // The request is a save REQUEST, not a completed save: emitting it
        // (or having its dialog cancelled) must never mark the draft clean.
        await Promise.resolve(onRequestProjectDefault(projectDefaultApplyPayload('auto', config, null), label));
      } catch (error) {
        showAutoNotice({ tone: 'error', message: displayAppError(t, error) });
      } finally {
        setAutoSaving(false);
      }
      return;
    }
    // The toolbar cannot subscribe to every JSON keystroke: recheck the live
    // editor snapshot on click before handing a saved template to the dialog.
    if (wfDraftDirty()) {
      setWfError(t('taskList.create.workflowDirty'));
      return;
    }
    // The apply target is the template the editor is bound to, not the
    // browsing selection: deleting an unrelated template must not change what
    // this action applies.
    const template = workflowTemplateForApply(workflowTemplateList, wfEditTemplateId);
    if (!template) {
      setWfError(t('taskList.create.noWorkflowTemplate'));
      return;
    }
    setWfSaving(true);
    try {
      await Promise.resolve(
        onRequestProjectDefault(
          projectDefaultApplyPayload('workflow', null, template.id),
          workflowTemplateDisplayName(template, t),
        ),
      );
      setWfError(null);
    } catch (error) {
      setWfNotice(null);
      setWfError(displayAppError(t, error));
    } finally {
      setWfSaving(false);
    }
  };

  const probeSelection = useProbeSelectedAgent();
  const toggleAvailableAgent = (agentType: string) => {
    if (!availableAgentMap.has(agentType)) probeSelection(agentType);
    setAvailableAgents((current) => {
      if (current.some((item) => item.provider === agentType)) return current.filter((item) => item.provider !== agentType);
      return [...current, { provider: agentType }];
    });
  };

  const updateAvailableAgentConfig = (agentType: string, patch: Partial<DynamicAgentRefDsl>) => {
    setAvailableAgents((current) => current.map((item) => item.provider === agentType ? { ...item, ...patch } : item));
  };

  const frame = (
    <>
      {embedded ? null : (
        <PageHeader
          variant="integrated"
          icon={<Route />}
          title={<span className="text-title">{t('runMode.title')}</span>}
        />
      )}

      <div className={cn('min-h-0 flex-1', embedded ? 'px-4 py-3' : 'px-6 pt-4', mode === 'workflow' ? 'flex flex-col gap-6 overflow-hidden' : 'space-y-6 overflow-y-auto pb-6')}>
        <div className={cn('flex shrink-0 gap-3', runContext ? 'flex-col' : 'flex-wrap items-center justify-between')}>
          {runContext ? (
            <RunContextExecutionPlanController
              projectId={runContext.projectId}
              taskId={runContext.taskId}
              taskUuid={runContext.taskUuid}
              runId={runContext.runId}
              onRunMode={() => undefined}
              onSaved={onExecutionPlanSaved}
              getDraft={() => ({ kind: 'auto', config: buildAutoConfig() })}
              applyDraft={(draft: RunExecutionPlanDraft) => {
                if (draft.kind !== 'auto') return;
                setMode('auto');
                applyAutoConfig(draft.config);
                setIsAutoTemplateDraft(false);
              }}
            />
          ) : (
            <>
              <RunModeTabsToolbar
                mode={mode}
                onModeChange={changeMode}
                workflowLabel={t('runMode.workflowSection')}
                autoLabel={t('runMode.autoSection')}
              />
              <ApplyProjectDefaultBar
                applyLabel={t('runMode.applyProjectDefault')}
                pendingLabel={t('runMode.saving')}
                disabled={readOnly
                  || !onRequestProjectDefault
                  || profileCatalog.status !== 'ready'
                  || (mode === 'workflow' && wfApplyDraftDirty)}
                pending={mode === 'auto' ? autoSaving : wfSaving}
                onApply={() => { void applyProjectDefault(); }}
              />
            </>
          )}
        </div>

        {profileCatalog.status === 'error' ? (
          <Alert variant="destructive" className="shrink-0 bg-destructive/5">
            <AlertTriangle />
            <AlertDescription className="flex flex-wrap items-center gap-3">
              <span>{profileCatalog.error.message}</span>
              <Button type="button" variant="outline" size="sm" onClick={profileCatalog.retry}>{t('workflowEditor.profileCatalogRetry')}</Button>
            </AlertDescription>
          </Alert>
        ) : null}

        {mode === 'auto' ? (
          <div className="space-y-6">
            {runContext ? null : <section className="space-y-3" data-auto-template-library="true">
              <TemplateActionRow
                label={t('runMode.autoTemplate')}
                picker={(
                  <Popover open={autoTemplatePickerOpen} onOpenChange={setAutoTemplatePickerOpen}>
                    <PopoverTrigger asChild>
                      <Button variant="outline" className="justify-between min-w-[200px]" aria-label={t('runMode.autoTemplate')}>
                        <span className="truncate">{templates.find((item) => item.id === activeTemplateId)?.name ?? (isAutoTemplateDraft ? t('runMode.unsavedAutoTemplate') : t('runMode.noAutoTemplate'))}</span>
                        <ChevronDown className="ml-2 size-4 shrink-0 opacity-50" />
                      </Button>
                    </PopoverTrigger>
                    <PopoverContent className="w-[280px] p-0" align="start">
                      <div className="p-1">
                        <button
                          type="button"
                          className={cn('flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-left text-xs hover:bg-accent', isAutoTemplateDraft && 'bg-accent text-accent-foreground')}
                          onClick={startAutoTemplate}
                        >
                          <Plus className="size-3.5" />
                          {t('runMode.newAutoTemplate')}
                        </button>
                      </div>
                      <Separator />
                      <div className="p-1">
                        <button
                          type="button"
                          className={cn('flex w-full items-center rounded-sm px-2 py-1.5 text-left text-xs hover:bg-accent', isNoAutoTemplateSelected(activeTemplateId, isAutoTemplateDraft) && 'bg-accent text-accent-foreground')}
                          onClick={() => selectAutoTemplate('__none__')}
                        >
                          {t('runMode.noAutoTemplate')}
                        </button>
                      </div>
                      {templates.length > 0 ? <Separator /> : null}
                      <div className={templatePickerSavedListClass}>
                        {templates.map((template) => {
                          const selected = template.id === activeTemplateId;
                          return (
                            <div key={template.id} className={cn('flex items-center gap-1 rounded-sm p-1', selected && 'bg-accent text-accent-foreground')}>
                              <button
                                type="button"
                                className="min-w-0 flex-1 truncate px-1 py-1 text-left text-xs"
                                onClick={() => selectAutoTemplate(template.id)}
                              >
                                {template.name}
                              </button>
                              <Button
                                variant="ghost"
                                size="icon-xs"
                                className="size-6 shrink-0"
                                aria-label={t('runMode.deleteAutoTemplate', { name: template.name })}
                                disabled={readOnly}
                                onClick={(event) => {
                                  event.stopPropagation();
                                  void deleteAutoTemplate(template.id).catch((error) => {
                                    showAutoNotice({ tone: 'error', message: displayAppError(t, error) });
                                  });
                                }}
                              >
                                <Trash2 className="size-3" />
                              </Button>
                            </div>
                          );
                        })}
                      </div>
                    </PopoverContent>
                  </Popover>
                )}
                saving={autoSaving}
                showSaveCurrent={!isAutoTemplateDraft && Boolean(activeTemplateId)}
                saveCurrentLabel={t('runMode.saveChanges')}
                savingLabel={t('runMode.saving')}
                saveCurrentDisabled={profileCatalog.status !== 'ready'}
                saveAsDisabled={profileCatalog.status !== 'ready'}
                onSaveCurrent={() => void saveCurrentTemplate()}
                name={templateName}
                namePlaceholder={t('runMode.autoTemplateName')}
                onNameChange={setTemplateName}
                saveAsLabel={t('runMode.saveAsTemplate')}
                onSaveAs={() => void saveAsTemplate()}
              />
            </section>}
            {autoNotice ? (
              autoNotice.tone === 'warning' ? (
                <Alert data-testid="auto-config-pruned-warning" className="border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300">
                  <AlertTriangle />
                  <AlertDescription className="text-current">{autoNotice.message}</AlertDescription>
                </Alert>
              ) : (
                <div className={cn('whitespace-pre-wrap rounded-md border px-3 py-2 text-sm', autoNotice.tone === 'success' ? 'border-emerald-500/20 bg-emerald-500/5 text-emerald-600' : 'border-destructive/30 bg-destructive/5 text-destructive')}>
                  {autoNotice.message}
                </div>
              )
            ) : null}

            <section className="flex flex-wrap gap-2">
              <Field label={<><Bot className="size-3.5" />{t('workflowEditor.dynamicAgentStrategy')}</>} required help={t('workflowEditor.dynamicAgentStrategyHelp')}>
                <Select value={agentStrategy} onValueChange={(value) => {
                  setAgentStrategy(value as 'fixed' | 'dynamic');
                  setModel('');
                  setPermissionMode('');
                  setConfigOptions({});
                  setModelBoundOverrides({});
                  setBootstrapConfigOptions({});
                  setBootstrapModelBoundOverrides({});
                  setAcceptanceConfigOptions({});
                  setAcceptanceModelBoundOverrides({});
                }}>
                  <SelectTrigger className="h-9 w-[180px]"><SelectValue /></SelectTrigger>
                  <SelectContent>
                    <SelectItem value="fixed">{t('workflowEditor.dynamicAgentStrategyFixed')}</SelectItem>
                    <SelectItem value="dynamic">{t('workflowEditor.dynamicAgentStrategyDynamic')}</SelectItem>
                  </SelectContent>
                </Select>
              </Field>

              {agentStrategy === 'fixed' ? (
                <Field label={t('runMode.agent')} required help={t('workflowEditor.dynamicFixedAgentHelp')}>
                  <Select value={agent} onValueChange={(value) => { probeSelection(value); setAgent(value); setModel(''); setPermissionMode(''); setAutoAccept(false); setConfigOptions({}); setModelBoundOverrides({}); }}>
                    <SelectTrigger className="h-9 w-[180px]"><SelectValue placeholder={t('conversation.home.selectAgent')} /></SelectTrigger>
                    <SelectContent>
                      {agentOptions.map(({ agent: item, selectable, reason }) => (
                        <SelectItem key={item.agentType} value={item.agentType} disabled={!selectable} textValue={item.displayName}>
                          <span className="block min-w-0">
                            <AgentIdentityLabel iconKey={item.iconKey} name={item.displayName} />
                            {!selectable && reason ? <span className="mt-0.5 block whitespace-normal text-ui-caption text-destructive">{reason}</span> : null}
                          </span>
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </Field>
              ) : (
                <Field label={t('workflowEditor.dynamicBootstrapAgent')} required help={t('workflowEditor.dynamicBootstrapAgentHelp')}>
                  <Select value={bootstrapAgent} onValueChange={(value) => { probeSelection(value); setBootstrapAgent(value); setBootstrapModel(''); setPermissionMode(''); setAutoAccept(false); setBootstrapConfigOptions({}); setAcceptanceModel(''); setAcceptanceConfigOptions({}); }}>
                    <SelectTrigger className="h-9 w-[180px]"><SelectValue placeholder={t('conversation.home.selectAgent')} /></SelectTrigger>
                    <SelectContent>
                      {agentOptions.map(({ agent: item, selectable, reason }) => (
                        <SelectItem key={item.agentType} value={item.agentType} disabled={!selectable} textValue={item.displayName}>
                          <span className="block min-w-0">
                            <AgentIdentityLabel iconKey={item.iconKey} name={item.displayName} />
                            {!selectable && reason ? <span className="mt-0.5 block whitespace-normal text-ui-caption text-destructive">{reason}</span> : null}
                          </span>
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </Field>
              )}

              {agentStrategy === 'fixed' && selectedAgent ? (
                <Field label={t('runMode.model')} help={t('workflowEditor.dynamicFixedModelHelp')}>
                  <div className="flex flex-wrap gap-2">
                    <AcpModelThoughtSelects
                      models={fixedModels}
                      modelValue={model}
                      agentType={selectedAgent?.agentType}
                      launchGeneration={selectedAgent?.launchGeneration}
                      configOptions={selectedAgent?.configOptions}
                      modelBoundCatalogs={selectedAgent?.modelBoundCatalogs}
                      configOptionValues={configOptions}
                      compact
                      triggerClassName="w-[220px] max-w-none rounded-md"
                      onModelChange={(value) => {
                        const modelId = value ?? '';
                        const switched = switchAcpModelBoundOverrides({
                          remembered: modelBoundOverrides,
                          previousModelId: model,
                          nextModelId: modelId,
                          currentOverrides: configOptions,
                          configOptions: selectedAgent?.configOptions,
                          modelBoundCatalogs: selectedAgent?.modelBoundCatalogs,
                        });
                        setModel(modelId);
                        setConfigOptions(switched.overrides);
                        setModelBoundOverrides(switched.remembered);
                      }}
                      onConfigOptionChange={(optionId, value) => {
                        const next = updateAcpConfigOptionOverride(configOptions, optionId, value);
                        setConfigOptions(next);
                        setModelBoundOverrides(rememberAcpModelBoundOverrides(
                          modelBoundOverrides,
                          model,
                          next,
                        ));
                      }}
                    />
                    {selectedAgent ? (
                      <AcpSingleConfigMenu
                        label={t('acp.permissionMode')}
                        value={permissionMode}
                        options={selectedAgent.supportedModes ?? []}
                        unspecifiedLabel={t('workflowEditor.permissionModeUnspecified')}
                        compact
                        triggerClassName="w-[220px] rounded-md"
                        autoAccept={autoAccept}
                        autoAcceptLabel={t('acp.autoAccept')}
                        onAutoAcceptChange={setAutoAccept}
                        onValueChange={(value) => setPermissionMode(value ?? '')}
                      />
                    ) : null}
                  </div>
                </Field>
              ) : null}

              {agentStrategy === 'dynamic' && acpShowsModelConfigSelect(bootstrapModels, selectedBootstrapAgent?.configOptions, bootstrapModel, selectedBootstrapAgent?.modelBoundCatalogs) ? (
                <Field label={t('workflowEditor.dynamicBootstrapModel')} help={t('workflowEditor.dynamicBootstrapModelHelp')}>
                  <AcpModelThoughtSelects
                    models={bootstrapModels}
                    modelValue={bootstrapModel}
                    agentType={selectedBootstrapAgent?.agentType}
                    launchGeneration={selectedBootstrapAgent?.launchGeneration}
                    configOptions={selectedBootstrapAgent?.configOptions}
                    modelBoundCatalogs={selectedBootstrapAgent?.modelBoundCatalogs}
                    configOptionValues={bootstrapConfigOptions}
                    compact
                    triggerClassName="w-[220px] max-w-none rounded-md"
                    onModelChange={(value) => {
                      const modelId = value ?? '';
                      const switched = switchAcpModelBoundOverrides({
                        remembered: bootstrapModelBoundOverrides,
                        previousModelId: bootstrapModel,
                        nextModelId: modelId,
                        currentOverrides: bootstrapConfigOptions,
                        configOptions: selectedBootstrapAgent?.configOptions,
                        modelBoundCatalogs: selectedBootstrapAgent?.modelBoundCatalogs,
                      });
                      setBootstrapModel(modelId);
                      setBootstrapConfigOptions(switched.overrides);
                      setBootstrapModelBoundOverrides(switched.remembered);
                    }}
                    onConfigOptionChange={(optionId, value) => {
                      const next = updateAcpConfigOptionOverride(bootstrapConfigOptions, optionId, value);
                      setBootstrapConfigOptions(next);
                      setBootstrapModelBoundOverrides(rememberAcpModelBoundOverrides(
                        bootstrapModelBoundOverrides,
                        bootstrapModel,
                        next,
                      ));
                    }}
                  />
                </Field>
              ) : null}

              {agentStrategy === 'dynamic' && acpShowsModelConfigSelect(acceptanceModels, selectedBootstrapAgent?.configOptions, acceptanceModel, selectedBootstrapAgent?.modelBoundCatalogs) ? (
                <Field label={t('workflowEditor.dynamicAcceptanceModel')} help={t('workflowEditor.dynamicAcceptanceModelHelp')}>
                  <AcpModelThoughtSelects
                    models={acceptanceModels}
                    modelValue={acceptanceModel}
                    agentType={selectedBootstrapAgent?.agentType}
                    launchGeneration={selectedBootstrapAgent?.launchGeneration}
                    configOptions={selectedBootstrapAgent?.configOptions}
                    modelBoundCatalogs={selectedBootstrapAgent?.modelBoundCatalogs}
                    configOptionValues={acceptanceConfigOptions}
                    compact
                    triggerClassName="w-[260px] max-w-none rounded-md"
                    onModelChange={(value) => {
                      const modelId = value ?? '';
                      const switched = switchAcpModelBoundOverrides({
                        remembered: acceptanceModelBoundOverrides,
                        previousModelId: acceptanceModel,
                        nextModelId: modelId,
                        currentOverrides: acceptanceConfigOptions,
                        configOptions: selectedBootstrapAgent?.configOptions,
                        modelBoundCatalogs: selectedBootstrapAgent?.modelBoundCatalogs,
                      });
                      setAcceptanceModel(modelId);
                      setAcceptanceConfigOptions(switched.overrides);
                      setAcceptanceModelBoundOverrides(switched.remembered);
                    }}
                    onConfigOptionChange={(optionId, value) => {
                      const next = updateAcpConfigOptionOverride(acceptanceConfigOptions, optionId, value);
                      setAcceptanceConfigOptions(next);
                      setAcceptanceModelBoundOverrides(rememberAcpModelBoundOverrides(
                        acceptanceModelBoundOverrides,
                        acceptanceModel,
                        next,
                      ));
                    }}
                  />
                </Field>
              ) : null}

              {agentStrategy === 'dynamic' && selectedBootstrapAgent ? (
                <Field label={t('workflowEditor.dynamicControlPermission')} help={t('workflowEditor.dynamicControlPermissionHelp')}>
                  <AcpSingleConfigMenu
                    label={t('acp.permissionMode')}
                    value={permissionMode}
                    options={selectedBootstrapAgent.supportedModes ?? []}
                    unspecifiedLabel={t('workflowEditor.permissionModeUnspecified')}
                    compact
                    triggerClassName="w-[220px] rounded-md"
                    autoAccept={autoAccept}
                    autoAcceptLabel={t('acp.autoAccept')}
                    onAutoAcceptChange={setAutoAccept}
                    onValueChange={(value) => setPermissionMode(value ?? '')}
                  />
                </Field>
              ) : null}

            </section>

            {agentStrategy === 'dynamic' ? (
              <section className="space-y-3">
                <Field label={t('workflowEditor.dynamicAvailableAgents')} required help={t('workflowEditor.dynamicAvailableAgentsHelp')}>
                  <div className="grid gap-2">
                    {agentOptions.map(({ agent: item, selectable, reason }) => {
                      const selected = availableAgentMap.has(item.agentType);
                      const selectedModel = availableAgentMap.get(item.agentType)?.model ?? '';
                      const selectedPermissionMode = availableAgentMap.get(item.agentType)?.permissionMode ?? '';
                      const selectedAutoAccept = Boolean(availableAgentMap.get(item.agentType)?.autoAccept);
                      return (
                        <div key={item.agentType} className={cn('flex items-center gap-2 rounded-md border border-border/60 bg-background/35 px-3 py-2', !selectable && 'opacity-60')}>
                          <button type="button" disabled={!selectable} className={cn('size-4 rounded border disabled:cursor-not-allowed', selected ? 'border-primary bg-primary' : 'border-border')} onClick={() => toggleAvailableAgent(item.agentType)} aria-label={item.displayName} />
                          <span className="min-w-0 flex-1 text-sm">
                            <AgentIdentityLabel iconKey={item.iconKey} name={item.displayName} />
                            {!selectable && reason ? <span className="mt-0.5 block text-xs text-destructive">{reason}</span> : null}
                          </span>
                          {selected ? (
                            <div className="flex flex-wrap items-center justify-end gap-2">
                              {acpShowsModelConfigSelect(item.supportedModels, item.configOptions, selectedModel, item.modelBoundCatalogs) ? (
                              <AcpModelThoughtSelects
                                models={item.supportedModels ?? []}
                                modelValue={selectedModel}
                                agentType={item.agentType}
                                launchGeneration={item.launchGeneration}
                                configOptions={item.configOptions}
                                modelBoundCatalogs={item.modelBoundCatalogs}
                                configOptionValues={availableAgentMap.get(item.agentType)?.configOptions}
                                compact
                                triggerClassName="h-8 w-[260px] max-w-none rounded-md text-xs"
                                onModelChange={(value) => {
                                  const current = availableAgentMap.get(item.agentType);
                                  const switched = switchAcpModelBoundOverrides({
                                    remembered: current?.modelBoundOverrides,
                                    previousModelId: current?.model,
                                    nextModelId: value,
                                    currentOverrides: current?.configOptions,
                                    configOptions: item.configOptions,
                                    modelBoundCatalogs: item.modelBoundCatalogs,
                                  });
                                  updateAvailableAgentConfig(item.agentType, {
                                    model: value || undefined,
                                    configOptions: switched.overrides,
                                    modelBoundOverrides: switched.remembered,
                                  });
                                }}
                                onConfigOptionChange={(optionId, value) => {
                                  const current = availableAgentMap.get(item.agentType);
                                  const configOptions = updateAcpConfigOptionOverride(current?.configOptions, optionId, value);
                                  updateAvailableAgentConfig(item.agentType, {
                                    configOptions,
                                    modelBoundOverrides: rememberAcpModelBoundOverrides(
                                      current?.modelBoundOverrides,
                                      current?.model,
                                      configOptions,
                                    ),
                                  });
                                }}
                              />
                              ) : null}
                                <AcpSingleConfigMenu
                                  label={t('acp.permissionMode')}
                                  value={selectedPermissionMode}
                                  options={item.supportedModes ?? []}
                                  unspecifiedLabel={t('workflowEditor.permissionModeUnspecified')}
                                  compact
                                  triggerClassName="h-8 w-[220px] rounded-md text-xs"
                                  autoAccept={selectedAutoAccept}
                                  autoAcceptLabel={t('acp.autoAccept')}
                                  onAutoAcceptChange={(enabled) => updateAvailableAgentConfig(item.agentType, { autoAccept: enabled || undefined })}
                                  onValueChange={(value) => updateAvailableAgentConfig(item.agentType, { permissionMode: value || undefined })}
                                />
                            </div>
                          ) : null}
                        </div>
                      );
                    })}
                  </div>
                </Field>
                <Field label={t('workflowEditor.dynamicAgentRoutingPrompt')} help={t('workflowEditor.dynamicAgentRoutingPromptHelp')}>
                  <Textarea className="min-h-20" value={routingPrompt} onChange={(event) => setRoutingPrompt(event.target.value)} placeholder={t('workflowEditor.dynamicAgentRoutingPromptPlaceholder')} />
                </Field>
              </section>
            ) : null}

            <section className="grid gap-4 md:grid-cols-2">
              <Field label={t('workflowEditor.allowedWorkflows')} help={t('workflowEditor.allowedWorkflowsHelp')}>
                <MultiToggle
                  items={workflowOptions.map(({ template, workflowId, selectable, reason }) => ({ id: workflowId || template.id, label: workflowTemplateDisplayName(template, t), selectable, reason }))}
                  selected={allowedWorkflowIds}
                  onChange={setAllowedWorkflowIds}
                  emptyLabel={t('workflowEditor.noWorkflowTemplates')}
                />
              </Field>
              <Field label={t('workflowEditor.allowedProfiles')} help={t('workflowEditor.allowedProfilesHelp')}>
                <MultiToggle
                  items={profiles.map((profile) => ({ id: profile.id, label: profile.name }))}
                  selected={allowedProfiles}
                  onChange={setAllowedProfiles}
                  emptyLabel={t('workflowEditor.noProfiles')}
                />
              </Field>
            </section>

            <section className="grid gap-3 md:grid-cols-3">
              {dynamicControlFields(t).map((item) => (
                <Field key={item.key} label={item.label} required help={item.help}>
                  <Input className="h-9" type="number" min={1} step={1} value={String(control[item.key])} onChange={(event) => setControl((current) => ({ ...current, [item.key]: parsePositiveInt(event.target.value) }))} />
                </Field>
              ))}
            </section>
          </div>
        ) : (
          <div className="flex min-h-0 flex-1 flex-col gap-4">
            <div className="shrink-0">
              <TemplateActionRow
              label={t('taskList.create.workflowTemplate')}
              picker={(
                <Popover open={wfTemplatePickerOpen} onOpenChange={setWfTemplatePickerOpen}>
                  <PopoverTrigger asChild>
                    <Button variant="outline" className="justify-between min-w-[200px]" aria-label={t('taskList.create.workflowTemplate')}>
                      <span className="truncate">{wfTemplateLabel}</span>
                      <ChevronDown className="ml-2 size-4 shrink-0 opacity-50" />
                    </Button>
                  </PopoverTrigger>
                  <PopoverContent className="w-[280px] p-0" align="start">
                    <div className="p-1">
                      <button
                        type="button"
                        className="flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-xs hover:bg-accent"
                        onClick={startWfBlank}
                      >
                        <Plus className="size-3.5" />
                        {t('taskList.create.newWorkflowTemplate')}
                      </button>
                    </div>
                    {workflowTemplateList.length > 0 ? <Separator /> : null}
                    <div className={templatePickerSavedListClass}>
                      {workflowTemplateList.map((tpl) => {
                        const selected = tpl.id === wfEditTemplateId;
                        const isDefault = tpl.isBuiltIn;
                        const sourceTag = workflowTemplateSourceTag(tpl);
                        return (
                          <div key={tpl.id} className={cn('flex items-center gap-1 rounded-sm p-1', selected && 'bg-accent text-accent-foreground')}>
                            <button
                              type="button"
                              className="flex min-w-0 flex-1 items-center gap-1.5 truncate px-1 py-1 text-left text-xs"
                              onClick={() => { selectWfTemplate(tpl.id); setWfTemplatePickerOpen(false); }}
                            >
                              <span className="min-w-0 truncate">{workflowTemplateDisplayName(tpl, t)}</span>
                              {sourceTag ? (
                                <span className={cn('inline-flex shrink-0 items-center rounded border px-1 py-px text-[0.65rem] font-normal leading-4', sourceTag.className)}>
                                  {t(`workflow.sourceTag.${sourceTag.source}`)}
                                </span>
                              ) : null}
                            </button>
                            {!readOnly && onForgeTemplate ? (
                              <Button
                                variant="ghost"
                                size="icon-xs"
                                className="size-6 shrink-0"
                                aria-label={t('runMode.forgeModifyTemplate', { name: workflowTemplateDisplayName(tpl, t) })}
                                onClick={() => {
                                  setWfTemplatePickerOpen(false);
                                  guardTransition(() => onForgeTemplate(tpl.id, workflowTemplateDisplayName(tpl, t), isDefault), 'page');
                                }}
                              >
                                <Hammer className="size-3" />
                              </Button>
                            ) : null}
                            <Button
                              variant="ghost"
                              size="icon-xs"
                              className="size-6 shrink-0"
                              disabled={readOnly || isDefault}
                              aria-label={isDefault ? t('taskList.create.defaultWorkflowReadonly') : t('taskList.create.deleteWorkflowTemplate', { name: tpl.name })}
                              onClick={() => { setWfTemplatePickerOpen(false); setWfDeleteTarget(tpl); }}
                            >
                              <Trash2 className="size-3" />
                            </Button>
                          </div>
                        );
                      })}
                    </div>
                  </PopoverContent>
                </Popover>
              )}
              auxiliaryAction={showWfLastUsedHint && lastUsedWfTemplate ? (
                <button
                  type="button"
                  className="rounded-full border border-primary/30 bg-primary/5 px-3 py-1 text-xs text-primary hover:bg-primary/10"
                  onClick={() => selectWfTemplate(lastUsedWfTemplate.id)}
                >
                  {t('taskList.create.selectLastUsedWorkflow', { name: workflowTemplateDisplayName(lastUsedWfTemplate, t) })}
                </button>
              ) : null}
              notice={showDefaultWorkflowSaveAsNotice ? t('taskList.create.defaultWorkflowSaveAsNotice') : null}
              showSaveCurrent={Boolean(wfEditTemplateId)}
              saveCurrentDisabled={profileCatalog.status !== 'ready' || wfSaveCurrentDisabled}
              saveAsDisabled={profileCatalog.status !== 'ready'}
              saving={wfSaving}
              saveCurrentLabel={t('taskList.create.saveCurrentWorkflow')}
              savingLabel={t('taskList.create.savingWorkflowTemplate')}
              onSaveCurrent={() => void saveWfCurrent()}
              restoreAction={selectedWfTemplate?.isBuiltIn && wfDefinitionChanged ? <Button size="sm" variant="outline" disabled={wfSaving} onClick={restoreWfDefinition}>{t('taskList.create.restoreOtherWorkflowChanges')}</Button> : null}
              name={wfSaveName}
              namePlaceholder={t('taskList.create.workflowTemplateName')}
              onNameChange={setWfSaveName}
              saveAsLabel={t('taskList.create.saveAsWorkflow')}
              onSaveAs={() => void saveWfAsNew()}
              />
            </div>

            {wfNotice ? (
              <div className="rounded-md border border-emerald-500/20 bg-emerald-500/5 px-3 py-2 text-xs text-emerald-600">{wfNotice}</div>
            ) : null}
            {wfError ? (
              <div className="whitespace-pre-wrap rounded-md border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive">{wfError}</div>
            ) : null}

            {/* Embedded workflow editor */}
            <div className="min-h-0 min-w-0 flex-1 overflow-hidden">
              {wfEditWorkflow ? (
                  <WorkflowEditor
                    className="h-full min-h-0"
                    value={wfEditWorkflow}
                    initialSessionDraft={workflowEditorSession.current ?? undefined}
                    sessionSnapshotRef={workflowEditorSession}
                    modelBindings={wfEditModelBindings}
                    agentRegistry={agentRegistry}
                    profileCatalog={profileCatalog}
                    workflowTemplates={effectiveWorkflowTemplates}
                    currentTemplateId={wfEditTemplateId}
                    dependencyProjects={dependencyProjects}
                    dependencyProjectId={repairTarget?.workflowTemplateId === wfEditTemplateId ? repairTarget.projectId : undefined}
                    focusDependencyId={repairTarget?.workflowTemplateId === wfEditTemplateId ? repairTarget.dependencyId : undefined}
                    saving={wfSaving}
                    currentTemplateName={selectedWfTemplate ? workflowTemplateDisplayName(selectedWfTemplate, t) : null}
                    focusNodeId={repairTarget?.workflowTemplateId === wfEditTemplateId ? repairTarget.nodeId : null}
                    validateModelBindings={selectedWfTemplate?.isBuiltIn === true}
                    showSaveAction={false}
                    allowAiDynamic={true}
                    onChange={setWfEditWorkflow}
                    onModelBindingsChange={setWfEditModelBindings}
                    onSave={async () => {
                      if (canUpdateWfTemplate) await saveWfCurrent();
                      else await saveWfAsNew();
                    }}
                  />
              ) : null}
              {!wfEditWorkflow ? (
                <div className="flex size-full min-h-0 items-center justify-center rounded-xl border border-dashed border-border bg-muted/20 text-sm text-muted-foreground">
                  {workflowTemplateList.length > 0
                    ? t('taskList.create.newWorkflowTemplate')
                    : t('taskList.create.noWorkflowTemplate')}
                </div>
              ) : null}
            </div>
          </div>
        )}
      </div>

      {/* Delete template confirmation dialog */}
      <AlertDialog open={!!wfDeleteTarget} onOpenChange={(open) => { if (!open) setWfDeleteTarget(null); }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t('taskList.create.deleteWorkflowTemplateTitle')}</AlertDialogTitle>
            <AlertDialogDescription>
              {t('taskList.create.deleteWorkflowTemplateDescription', { name: wfDeleteTarget?.name ?? '' })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t('common.close')}</AlertDialogCancel>
            <AlertDialogAction disabled={wfSaving} onClick={() => { void deleteWfTemplate(); }}>
              {t('taskList.create.deleteWorkflowTemplateAction')}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      {/* Unsaved-changes guard: confirm before a transition discards edits */}
      <AlertDialog open={Boolean(pendingDiscard)} onOpenChange={(open) => { if (!open) cancelPendingDiscard(); }}>
        <AlertDialogContent data-discard-draft-dialog="true">
          <AlertDialogHeader>
            <AlertDialogTitle>{t('runMode.discardDraftTitle')}</AlertDialogTitle>
            <AlertDialogDescription>{t('runMode.discardDraftDescription')}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel data-discard-action="cancel" onClick={cancelPendingDiscard}>{t('common.cancel')}</AlertDialogCancel>
            <AlertDialogAction data-discard-action="confirm" disabled={wfSaving || autoSaving} onClick={confirmPendingDiscard}>{t('common.discard')}</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  );

  if (embedded) {
    return (
      <div data-right-workspace-resource="auto-config" className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {frame}
      </div>
    );
  }
  return (
    <Page flush className="flex flex-col">
      {frame}
    </Page>
  );
}

function Field({ label, children, required = false, help }: { label: ReactNode; children: ReactNode; required?: boolean; help?: string }) {
  return (
    <div className="grid gap-1.5 text-sm">
      <div className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
        <span className="inline-flex min-w-0 items-center gap-1.5">{label}</span>
        {required ? <span className="text-destructive">*</span> : null}
        {help ? (
          <TooltipProvider>
            <Tooltip>
              <TooltipTrigger asChild>
                <Button type="button" variant="ghost" size="icon-xs" className="size-5 rounded-full" aria-label={help} onClick={(e) => e.preventDefault()}>
                  <CircleHelp className="size-3.5" />
                </Button>
              </TooltipTrigger>
              <TooltipContent side="top" className="max-w-72 whitespace-normal text-xs">{help}</TooltipContent>
            </Tooltip>
          </TooltipProvider>
        ) : null}
      </div>
      {children}
    </div>
  );
}

function MultiToggle({ items, selected, onChange, emptyLabel }: { items: Array<{ id: string; label: string; selectable?: boolean; reason?: string }>; selected: string[]; onChange: (selected: string[]) => void; emptyLabel: string }) {
  if (items.length === 0) return <div className="rounded-md border border-border/60 px-3 py-2 text-xs text-muted-foreground">{emptyLabel}</div>;
  const selectedSet = new Set(selected);
  const selectableItems = items.filter((item) => item.selectable ?? true);
  const invalidItems = items.filter((item) => item.selectable === false);
  return (
    <div className="space-y-2">
      <div className="flex flex-wrap gap-2">
        {selectableItems.map((item, index) => {
          const active = selectedSet.has(item.id);
          return (
            <Tooltip key={`${item.id}-${index}`}>
              <TooltipTrigger asChild>
                <button
                  type="button"
                  className={cn('max-w-full rounded-full border px-2.5 py-1 text-xs transition-colors', active ? 'border-primary/40 bg-primary/10 text-primary' : 'border-border/60 bg-background/35 text-muted-foreground hover:text-foreground')}
                  onClick={() => onChange(active ? selected.filter((id) => id !== item.id) : [...selected, item.id])}
                >
                  <span className="block max-w-52 truncate">{item.label}</span>
                </button>
              </TooltipTrigger>
              <TooltipContent className="max-w-[360px] break-all">{item.id}</TooltipContent>
            </Tooltip>
          );
        })}
      </div>
      {invalidItems.length > 0 ? (
        <TooltipProvider>
          <div className="pt-0.5">
            <div className="flex flex-wrap gap-2">
              {invalidItems.map((item, index) => (
                <span key={`${item.id}-${index}`} className="inline-flex max-w-full items-center gap-1.5 rounded-full border border-border/60 bg-background/25 px-2.5 py-1 text-xs text-muted-foreground">
                  <span className="block max-w-44 truncate">{item.label}</span>
                  {item.reason ? (
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <span className="inline-flex size-4 items-center justify-center rounded-full text-destructive" aria-label={item.reason}>
                          <AlertTriangle className="size-3.5" />
                        </span>
                      </TooltipTrigger>
                      <TooltipContent className="max-w-72 whitespace-normal text-xs">
                        {item.reason}
                      </TooltipContent>
                    </Tooltip>
                  ) : null}
                </span>
              ))}
            </div>
          </div>
        </TooltipProvider>
      ) : null}
    </div>
  );
}

function dynamicControlFields(t: (key: string) => string): Array<{ key: Exclude<keyof DynamicControlDsl, 'allowNestedDynamic'>; label: string; help: string }> {
  return [
    { key: 'maxDynamicNodes', label: t('workflowEditor.maxDynamicNodes'), help: t('workflowEditor.maxDynamicNodesHelp') },
    { key: 'maxFanout', label: t('workflowEditor.maxFanout'), help: t('workflowEditor.maxFanoutHelp') },
    { key: 'maxDepth', label: t('workflowEditor.maxDepth'), help: t('workflowEditor.maxDepthHelp') },
    { key: 'maxParallel', label: t('workflowEditor.maxParallel'), help: t('workflowEditor.maxParallelHelp') },
    { key: 'maxGroupDepth', label: t('workflowEditor.maxGroupDepth'), help: t('workflowEditor.maxGroupDepthHelp') },
    { key: 'maxWorkflowInvocations', label: t('workflowEditor.maxWorkflowInvocations'), help: t('workflowEditor.maxWorkflowInvocationsHelp') },
  ];
}

function parsePositiveInt(value: string) {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? Math.max(1, Math.trunc(parsed)) : 1;
}

function loadLegacyAutoTemplates(): AutoTemplate[] {
  if (typeof localStorage === 'undefined') return [];
  try {
    const parsed = JSON.parse(localStorage.getItem(AUTO_TEMPLATE_STORAGE_KEY) ?? '[]');
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

function clearLegacyAutoTemplates() {
  if (typeof localStorage === 'undefined') return;
  localStorage.removeItem(AUTO_TEMPLATE_STORAGE_KEY);
}
