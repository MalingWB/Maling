import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import {
  getAgentRegistry, getConversationWorkspaces, getGitBranchPickerSnapshot, getMulticaAutoExecuteSettings,
  saveMulticaAutoExecuteConcurrency, saveMulticaAutoExecuteProject,
} from '@/api';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import {
  AcpModelThoughtSelects, rememberAcpModelBoundOverrides, switchAcpModelBoundOverrides, updateAcpConfigOptionOverride,
} from '@/components/acp/AcpModelThoughtSelects';
import { AcpSingleConfigMenu } from '@/components/acp/AcpSingleConfigMenu';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetFooter, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Switch } from '@/components/ui/switch';
import { displayAppError } from '@/i18n';
import { normalizeConversationDirectConfigForSubmit } from '@/lib/conversation-run-mode-config';
import { normalizeConfigOptionOverrides, selectableAgentOptions, validateDirectConfig } from '@/lib/run-mode-validation';
import type { MulticaAutoExecuteSettingsVm, MulticaAutoProjectConfigVm } from '@/types';
import { RemoteTaskOptions } from './RemoteTaskFilters';
import { readFailure, useTaskRead, type AccessLost, type BoardScope } from './remoteTaskReads';

const CONCURRENCY_OPTIONS = [1, 2, 3, 4];
const trigger = 'w-full min-w-0 max-w-full [&_[data-slot=select-value]]:truncate';
const optionMenu = 'w-[var(--radix-select-trigger-width)] min-w-0 max-w-[var(--radix-select-content-available-width)] whitespace-normal [overflow-wrap:anywhere]';
interface Props {
  scope: BoardScope;
  registrationId: string;
  autoNegotiated?: boolean;
  initialProjectId: string | null;
  onAccessLost: AccessLost;
  onSaved: () => void;
  onClose: () => void;
}

async function localOptions() {
  const [workspaces, registry] = await Promise.all([getConversationWorkspaces(), getAgentRegistry()]);
  return { workspaces, registry };
}

export function RemoteAutoExecuteSheet({ scope, registrationId, autoNegotiated, initialProjectId, onAccessLost, onSaved, onClose }: Props) {
  const { t } = useTranslation();
  const readOnly = useReadOnlyExperience();
  const { state: initial, load } = useTaskRead<MulticaAutoExecuteSettingsVm>(onAccessLost);
  const { state: local, load: loadLocal } = useTaskRead<Awaited<ReturnType<typeof localOptions>>>();
  const { state: branches, load: loadBranches } = useTaskRead<string[]>();
  const [saved, setSaved] = useState<MulticaAutoExecuteSettingsVm>();
  const [remoteProjectId, setRemoteProjectId] = useState(initialProjectId ?? '');
  const [draft, setDraft] = useState<MulticaAutoProjectConfigVm>();
  const [saving, setSaving] = useState<'project' | 'concurrency' | null>(null);
  const [error, setError] = useState<string>();
  const writing = useRef(false);
  const mounted = useRef(false);
  useLayoutEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useEffect(() => { void load('auto', getMulticaAutoExecuteSettings); }, [load]);
  useEffect(() => { void loadLocal('options', localOptions); }, [loadLocal]);

  const settings = saved ?? initial?.value;
  const existing = settings?.projects.find(item => item.workspaceId === scope.workspaceId && item.remoteProjectId === remoteProjectId);
  const entry: MulticaAutoProjectConfigVm = draft ?? existing ?? {
    workspaceId: scope.workspaceId, remoteProjectId, projectId: '', enabled: false, baseBranch: '', direct: { agentType: '' },
  };
  const { direct, projectId, baseBranch } = entry;
  const workspace = local?.value?.workspaces.find(item => item.projectId === projectId);
  // A baseline is only a source for a future worktree. Never check out the branch in the user's repository.
  const branchKey = workspace && JSON.stringify([workspace.projectId, workspace.workspacePath]);
  const readBranches = useCallback(() => {
    if (!workspace || !branchKey) return;
    return loadBranches(branchKey, async () => {
      const snapshot = await getGitBranchPickerSnapshot(workspace.projectId, workspace.workspacePath);
      return snapshot.branches.filter(branch => branch.targetOid).map(branch => branch.name);
    });
  }, [workspace, branchKey, loadBranches]);
  useEffect(() => { void readBranches(); }, [readBranches]);
  const branchPage = branches?.key === branchKey ? branches : undefined;
  const registry = local?.value?.registry ?? null;
  const agents = selectableAgentOptions(registry, t);
  const agent = agents.find(option => option.selectable && option.agent.agentType === direct.agentType)?.agent;
  const issue = direct.agentType && registry ? validateDirectConfig(direct, registry, t)[0] : undefined;
  const valid = !!agent && !issue && !!workspace && branchPage?.value?.includes(baseBranch);
  const disabling = !!existing?.enabled && !entry.enabled;
  const canSave = !readOnly && !saving && !!draft && !!remoteProjectId && (valid || disabling);
  function change(patch: Partial<MulticaAutoProjectConfigVm>) {
    setError(undefined);
    setDraft({ ...entry, ...patch });
  }
  async function save(value: number | MulticaAutoProjectConfigVm) {
    if (writing.current || readOnly) return;
    writing.current = true;
    setSaving(typeof value === 'number' ? 'concurrency' : 'project');
    setError(undefined);
    try {
      const next = await (typeof value === 'number' ? saveMulticaAutoExecuteConcurrency(value) : saveMulticaAutoExecuteProject(value));
      if (!mounted.current) return;
      setSaved(next);
      if (typeof value !== 'number') {
        setDraft(undefined);
        onSaved();
        onClose();
      }
    } catch (cause) {
      if (!mounted.current) return;
      readFailure(cause, onAccessLost);
      setError(cause && typeof cause === 'object' && 'code' in cause && cause.code === 'multica.invalid-auto-setting'
        ? t('remote.auto.invalid') : displayAppError(t, cause));
    } finally {
      writing.current = false;
      if (mounted.current) setSaving(null);
    }
  }
  function saveProject() {
    if (!canSave) return;
    // A missing local resource must not prevent switching off an existing project.
    if (!valid && existing && disabling) return void save({ ...existing, enabled: false });
    if (!agent) return;
    const { configOptions } = normalizeConfigOptionOverrides(agent, direct.configOptions, direct.modelId);
    const normalized = normalizeConversationDirectConfigForSubmit({ ...direct, autoAccept: false, configOptions });
    if (normalized) void save({ ...entry, direct: normalized });
  }
  const busy = !!saving;
  const loading = <span role="status" className="flex items-center gap-2 text-xs text-muted-foreground">
    <Loader2 className="size-4 animate-spin" />{t('remote.auto.loading')}
  </span>;
  const retry = (action: () => void) => <div role="alert" className="flex flex-wrap items-center gap-2 text-xs text-destructive">
    {t('remote.auto.loadFailed')}<Button variant="outline" size="sm" onClick={action}>{t('common.retry')}</Button>
  </div>;
  return <Sheet open onOpenChange={open => { if (!open && !writing.current) onClose(); }}>
    <SheetContent data-testid="remote-auto-sheet" aria-describedby={undefined} closeLabel={t('common.close')}
      resizeStorageKey="remote-auto-execution" minSize={320} defaultSize={480} maxSize={800}
      className="min-h-0 min-w-0 gap-0 overflow-hidden">
      <SheetHeader className="shrink-0 pr-12"><SheetTitle>{t('remote.auto.title')}</SheetTitle></SheetHeader>
      <div className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
        {autoNegotiated === false && <p role="status" className="text-sm leading-relaxed">
          {t('remote.auto.notNegotiated')}
        </p>}
        {!settings ? (!initial || initial.status === 'loading' ? loading : retry(() => void load('auto', getMulticaAutoExecuteSettings))) : <>
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 pb-4">
            <Label htmlFor="remote-auto-limit">{t('remote.auto.concurrency')}</Label>
            <Select value={String(settings.concurrency)} disabled={busy || readOnly} onValueChange={value => void save(Number(value))}>
              <SelectTrigger size="sm" id="remote-auto-limit" data-testid="remote-auto-concurrency">
                {saving === 'concurrency' && <Loader2 className="animate-spin" />}<SelectValue />
              </SelectTrigger>
              <SelectContent>{CONCURRENCY_OPTIONS.map(value => <SelectItem key={value} value={String(value)}>{value}</SelectItem>)}</SelectContent>
            </Select>
          </div>
          <div className="space-y-2">
            <p className="font-medium">{t('remote.board.project')}</p>
            <RemoteTaskOptions scope={scope} registrationId={registrationId} allowAll={false} disabled={busy}
              value={remoteProjectId || undefined} onAccessLost={onAccessLost} onChange={id => {
                if (!id || id === remoteProjectId) return;
                setRemoteProjectId(id); setDraft(undefined); setError(undefined);
              }} />
          </div>
          {remoteProjectId && <>
            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <Label htmlFor="remote-auto-enabled">{t('remote.auto.enable')}</Label>
                <Switch id="remote-auto-enabled" data-testid="remote-auto-enabled" checked={entry.enabled} disabled={busy || readOnly}
                  onCheckedChange={enabled => change({ enabled })} />
              </div>
              <p className="text-xs leading-relaxed text-muted-foreground">{t('remote.auto.policy')}</p>
            </div>
            {!local?.value ? (!local || local.status === 'loading' ? loading : retry(() => void loadLocal('options', localOptions))) : <>
              <div className="space-y-2">
                <Label htmlFor="remote-auto-local">{t('remote.auto.local')}</Label>
                <Select value={projectId} disabled={busy} onValueChange={id => change({ projectId: id, baseBranch: '' })}>
                  <SelectTrigger className={trigger} id="remote-auto-local" data-testid="remote-auto-local">
                    <SelectValue placeholder={t('common.selectWorkspace')}>{workspace?.name ?? projectId}</SelectValue>
                  </SelectTrigger>
                  <SelectContent align="start" className={optionMenu}>{local.value.workspaces.map(item => <SelectItem key={item.projectId} value={item.projectId}>
                    <span className="block min-w-0">
                      <span className="block font-medium">{item.name}</span>
                      <span className="block break-all text-xs text-muted-foreground">{item.workspacePath}</span>
                    </span>
                  </SelectItem>)}</SelectContent>
                </Select>
                {projectId && !workspace && <p role="alert" className="text-xs text-destructive">{t('remote.auto.invalid')}</p>}
              </div>
              {workspace && <div className="space-y-2">
                <Label htmlFor="remote-auto-base">{t('remote.auto.branch')}</Label>
                {!branchPage?.value ? (!branchPage || branchPage.status === 'loading' ? loading : retry(() => void readBranches())) : <>
                  <Select value={baseBranch} disabled={busy || !branchPage.value.length} onValueChange={name => change({ baseBranch: name })}>
                    <SelectTrigger className={trigger} id="remote-auto-base" data-testid="remote-auto-branch">
                      <SelectValue placeholder={t('remote.auto.branch')}>{baseBranch}</SelectValue>
                    </SelectTrigger>
                    <SelectContent align="start" className={optionMenu}>
                      {branchPage.value.map(name => <SelectItem key={name} value={name} className="break-all">{name}</SelectItem>)}
                    </SelectContent>
                  </Select>
                  {(!branchPage.value.length || (baseBranch && !branchPage.value.includes(baseBranch))) &&
                    <p role="alert" className="text-xs text-destructive">{t('conversation.branchPicker.unavailable')}</p>}
                </>}
              </div>}
              <div className="space-y-2">
                <Label htmlFor="remote-auto-agent">{t('runMode.agent')}</Label>
                <Select value={direct.agentType} disabled={busy} onValueChange={agentType => change({ direct: { agentType } })}>
                  <SelectTrigger className={trigger} id="remote-auto-agent" data-testid="remote-auto-agent">
                    <SelectValue placeholder={t('conversation.home.selectAgent')} />
                  </SelectTrigger>
                  <SelectContent align="start" className={optionMenu}>{agents.map(({ agent: item, selectable, reason }) =>
                    <SelectItem key={item.agentType} value={item.agentType} disabled={!selectable}>
                      {item.displayName}{reason && ` · ${reason}`}
                    </SelectItem>)}</SelectContent>
                </Select>
                {issue && <p role="alert" className="text-xs text-destructive">{issue}</p>}
                {agent && <div className="flex min-w-0 flex-wrap gap-2" key={agent.agentType}>
                  <AcpModelThoughtSelects agentType={agent.agentType} models={agent.supportedModels ?? []} modelValue={direct.modelId}
                    configOptions={agent.configOptions} modelBoundCatalogs={agent.modelBoundCatalogs} configOptionValues={direct.configOptions}
                    disabled={busy} align="start" triggerClassName="min-w-0 max-w-full" onModelChange={modelId => {
                      const switched = switchAcpModelBoundOverrides({ remembered: direct.modelBoundOverrides, previousModelId: direct.modelId,
                        nextModelId: modelId, currentOverrides: direct.configOptions, configOptions: agent.configOptions, modelBoundCatalogs: agent.modelBoundCatalogs });
                      change({ direct: { ...direct, modelId, configOptions: switched.overrides, modelBoundOverrides: switched.remembered } });
                    }} onConfigOptionChange={(optionId, value) => {
                      const configOptions = updateAcpConfigOptionOverride(direct.configOptions, optionId, value);
                      change({ direct: { ...direct, configOptions,
                        modelBoundOverrides: rememberAcpModelBoundOverrides(direct.modelBoundOverrides, direct.modelId, configOptions) } });
                    }} />
                  <AcpSingleConfigMenu label={t('acp.permissionMode')} options={agent.supportedModes ?? []} value={direct.permissionMode}
                    unspecifiedLabel={t('workflowEditor.permissionModeUnspecified')} disabled={busy} align="start" triggerClassName="min-w-0 max-w-full"
                    onValueChange={permissionMode => change({ direct: { ...direct, permissionMode } })} />
                </div>}
              </div>
            </>}
          </>}
        </>}
        {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
      </div>
      <SheetFooter className="shrink-0 flex-row flex-wrap justify-end gap-2">
        <Button type="button" variant="outline" disabled={busy} onClick={onClose}>{t('common.close')}</Button>
        {!readOnly && <Button type="button" data-testid="remote-auto-save" disabled={!canSave} onClick={saveProject}>
          {saving === 'project' && <Loader2 className="animate-spin" />}{t('common.save')}
        </Button>}
      </SheetFooter>
    </SheetContent>
  </Sheet>;
}
