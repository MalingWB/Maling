import { useLayoutEffect, useRef, useState, type ComponentProps } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { displayAppError } from '@/i18n';
import { mergeProjectRunModeDefault, type ProjectRunModeDefault } from '@/lib/conversation-run-mode-config';
import type { ConversationRunModeVm, ConversationWorkspaceVm } from '@/types';
import { RunModeManagementPage } from './RunModeManagementPage';

type ProjectAction =
  | { kind: 'apply'; selection: ProjectRunModeDefault; label: string }
  | { kind: 'forge'; templateId: string; copy: boolean; label: string };

type ProjectActions = {
  homeProjectId: string;
  workspaces: ConversationWorkspaceVm[];
  load: (id: string) => Promise<ConversationRunModeVm | undefined>;
  save: (mode: ConversationRunModeVm, id: string) => Promise<void>;
  forge?: (templateId: string, name: string, copy: boolean, projectId: string, isCurrent: () => boolean) => void | Promise<void>;
};

type Props = ProjectActions & Omit<ComponentProps<typeof RunModeManagementPage>, 'onRequestProjectDefault' | 'onForgeTemplate' | 'runContext' | 'embedded'>;

export function ProjectRunModeManagement({ homeProjectId, workspaces, load, save, forge, ...page }: Props) {
  const { t } = useTranslation();
  const [action, setAction] = useState<ProjectAction | null>(null);
  const [appliedTo, setAppliedTo] = useState<string>();
  function open(next: ProjectAction) {
    setAppliedTo(undefined);
    setAction(next);
  }
  return <>
    {appliedTo && <p role="status" className="shrink-0 px-6 pt-2 text-xs text-muted-foreground">{appliedTo} · {t('runMode.applyProjectDefaultSuccess')}</p>}
    <RunModeManagementPage {...page}
      onRequestProjectDefault={workspaces.length ? (selection, label) => open({ kind: 'apply', selection, label }) : undefined}
      onForgeTemplate={workspaces.length && forge ? (templateId, label, copy) => open({ kind: 'forge', templateId, label, copy }) : undefined}
    />
    {action && <TargetProjectDialog action={action} homeProjectId={homeProjectId} workspaces={workspaces}
      load={load} save={save} forge={forge} onClose={() => setAction(null)} onApplied={setAppliedTo} />}
  </>;
}

function TargetProjectDialog({ action, workspaces, homeProjectId, load, save, forge, onClose, onApplied }: ProjectActions & {
  action: ProjectAction;
  onClose: () => void;
  onApplied: (name: string) => void;
}) {
  const { t } = useTranslation();
  const [id, setId] = useState(() => workspaces.some(w => w.projectId === homeProjectId) ? homeProjectId : workspaces.length === 1 ? workspaces[0].projectId : '');
  const target = workspaces.find(w => w.projectId === id);
  const [phase, setPhase] = useState<'idle' | 'loading' | 'saving'>('idle');
  const [error, setError] = useState<string>();
  const inFlight = useRef(false);
  const active = useRef(true);
  useLayoutEffect(() => { active.current = true; return () => { active.current = false; }; }, []);
  useLayoutEffect(() => {
    if (id && !target) { active.current = false; onClose(); }
  }, [id, target, onClose]);

  function close() {
    if (phase === 'saving') return;
    active.current = false;
    onClose();
  }
  async function confirm() {
    if (!target || inFlight.current) return;
    inFlight.current = true;
    setError(undefined);
    setPhase('loading');
    try {
      if (action.kind === 'forge') {
        await forge?.(action.templateId, action.label, action.copy, id, () => active.current);
      } else {
        const previous = await load(id);
        if (!active.current) return;
        if (!previous) { setError(t('common.operationFailed')); return; }
        setPhase('saving');
        await save(mergeProjectRunModeDefault(previous, action.selection), id);
        if (active.current) onApplied(target.name);
      }
      if (active.current) onClose();
    } catch (err) {
      if (active.current) setError(displayAppError(t, err));
    } finally {
      inFlight.current = false;
      if (active.current) setPhase('idle');
    }
  }
  const isApply = action.kind === 'apply';
  return <Dialog open onOpenChange={(open) => { if (!open) close(); }}>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>{t(isApply ? 'runMode.applyTargetTitle' : 'runMode.forgeTargetTitle')}</DialogTitle>
        <DialogDescription>{isApply
          ? t('runMode.applyTargetDescription', { mode: action.label })
          : t('runMode.forgeTargetDescription', { name: action.label })}</DialogDescription>
      </DialogHeader>
      <Select value={target?.projectId ?? ''} disabled={phase !== 'idle'} onValueChange={(next) => { setId(next); setError(undefined); }}>
        <SelectTrigger aria-label={t('runMode.project')} className="w-full min-w-0"><SelectValue placeholder={t('runMode.project')}>{target?.name}</SelectValue></SelectTrigger>
        <SelectContent>{workspaces.map(w => <SelectItem key={w.projectId} value={w.projectId} textValue={w.name}>
          <span className="block truncate">{w.name}</span><span className="block truncate text-xs text-muted-foreground">{w.workspacePath}</span>
        </SelectItem>)}</SelectContent>
      </Select>
      {error && <p role="alert" className="break-words text-sm text-destructive">{error}</p>}
      <DialogFooter>
        <Button variant="outline" disabled={phase === 'saving'} onClick={close}>{t('common.cancel')}</Button>
        <Button disabled={!target || phase !== 'idle'} onClick={() => void confirm()}>
          {phase !== 'idle' && <Loader2 aria-hidden="true" className="size-4 animate-spin" />}
          {t(isApply ? 'runMode.applyTargetDialogApply' : 'runMode.forgeTargetDialogStart')}
        </Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>;
}
