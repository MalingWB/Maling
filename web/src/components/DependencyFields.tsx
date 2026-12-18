import { useTranslation } from 'react-i18next';
import { Checkbox } from '@/components/ui/checkbox';
import { executableKinds } from '@/lib/workflow-dependency';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import type { ConversationWorkspaceVm, DependencyCandidate, DependencyUsage, WorkflowDependency } from '@/types';

export function DependencyCaption({ item }: { item: DependencyCandidate | WorkflowDependency }) {
  const { t } = useTranslation();
  return <div className="min-w-0 break-all text-xs leading-relaxed">
    <strong className="font-medium text-foreground">{item.name}</strong>
    <span className="text-muted-foreground"> · {t(`workflowDependency.kind.${item.kind}`)} · {'status' in item
      ? t(`workflowDependency.status.${item.status}`)
      : t(item.digest ? 'workflowDependency.action.retain' : 'workflowDependency.status.external')}</span>
    {'source' in item && <p className="text-muted-foreground">{[item.source, ...item.via].filter(Boolean).join(' → ')}</p>}
    {item.digest && <p className="font-mono text-[0.65rem] text-muted-foreground">{item.digest}</p>}
    {'usage' in item && item.digest && item.usage === 'required' && !executableKinds.has(item.kind) &&
      <p className="break-words text-muted-foreground">{t('workflowDependency.deliveryOnly')}</p>}
  </div>;
}

export function DependencyUsageField({ value, onChange, disabled }: {
  value: DependencyUsage; onChange: (usage: DependencyUsage) => void; disabled?: boolean;
}) {
  const { t } = useTranslation();
  return <label className="inline-flex min-w-0 items-center gap-1.5 break-words text-xs">
    <Checkbox data-dependency-required checked={value === 'required'} disabled={disabled}
      onCheckedChange={checked => onChange(checked === true ? 'required' : 'optional')} />
    {t('workflowDependency.usage.required')}
  </label>;
}

export function TargetProjectSelect({ target, workspaces, disabled, onChange }: {
  target?: ConversationWorkspaceVm; workspaces: ConversationWorkspaceVm[]; disabled?: boolean; onChange: (id: string) => void;
}) {
  const { t } = useTranslation();
  return <Select value={target?.projectId ?? ''} disabled={disabled} onValueChange={onChange}>
    <SelectTrigger aria-label={t('runMode.project')} className="w-full min-w-0"><SelectValue placeholder={t('runMode.project')}>{target?.name}</SelectValue></SelectTrigger>
    <SelectContent>{workspaces.map(w => <SelectItem key={w.projectId} value={w.projectId} textValue={w.name}>
      <span className="block truncate">{w.name}</span><span className="block truncate text-xs text-muted-foreground">{w.workspacePath}</span>
    </SelectItem>)}</SelectContent>
  </Select>;
}
