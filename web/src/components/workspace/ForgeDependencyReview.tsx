import { useState, type Ref } from 'react';
import { ChevronDown, Loader2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { DependencyCaption, DependencyUsageField } from '@/components/DependencyFields';
import { bindsStage, executableKinds, MAX_PLANNED_STAGES, PURPOSE_LIMIT, STAGE_ID, validDisposition, type DependencyReview, type ReviewEdits } from '@/lib/workflow-dependency';
import type { DependencyAction, DependencyDecision } from '@/types';

type ReviewRow = DependencyReview['rows'][number];
const smallButton = 'h-auto max-w-full whitespace-normal break-words px-2 py-1 text-xs';

interface ReviewProps {
  review: DependencyReview;
  disabled: boolean;
  saving: boolean;
  onEdit: (next: ReviewEdits | null) => void;
  onApply: () => void;
}

export function ForgeDependencyReview({ triggerRef, open, onOpenChange, ...props }: ReviewProps & {
  triggerRef: Ref<HTMLButtonElement>;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}) {
  const { t } = useTranslation();
  const { draft, rows, pending } = props.review;
  return <Collapsible data-forge-dependencies open={open} defaultOpen={open === undefined && !props.review.ready} onOpenChange={onOpenChange} className="min-w-0 border-t border-border/50 pt-2">
    <CollapsibleTrigger asChild disabled={!!draft.editing}>
      <Button ref={triggerRef} type="button" variant="ghost" size="sm" className="group h-auto w-full flex-wrap justify-start gap-x-2 gap-y-1 whitespace-normal px-0 py-1 text-start has-[>svg]:px-0">
        <span className="text-sm font-medium">{t('forge.preview.materials')}</span>
        <span className="text-xs font-normal tabular-nums text-muted-foreground">{rows.length}</span>
        {pending > 0 && <span className="text-xs font-normal text-muted-foreground">{t('workflowDependency.pending', { count: pending })}</span>}
        <ChevronDown aria-hidden className="ms-auto size-3.5 shrink-0 text-muted-foreground group-data-[state=closed]:-rotate-90" />
      </Button>
    </CollapsibleTrigger>
    <CollapsibleContent><DependencyRows {...props} /></CollapsibleContent>
  </Collapsible>;
}

/** Group by the original recommendation, not the edits: confirming an item must not move its neighbours. */
function DependencyRows({ review, disabled, saving, onEdit, onApply }: ReviewProps) {
  const { t } = useTranslation();
  const { draft, rows, stages, ready, dirty, invalid } = review;
  const groups = new Map<string, ReviewRow[]>();
  for (const row of rows) {
    const action = row.suggestion[0]?.action;
    const key = !['available', 'external'].includes(row.candidate.status) ? 'problems' : action ? `action.${action}` : 'unplanned';
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key)!.push(row);
  }
  const approve = ({ candidate, suggestion }: ReviewRow, items: DependencyDecision[]) => {
    const approved = new Map(draft.approved);
    // Reverting a post-generation edit must not stale a trial that still matches the saved definition.
    const unchanged = stages && items.length === suggestion.length && items.every((item, i) => {
      const previous = suggestion[i];
      return item.action === previous.action && item.purpose === previous.purpose && item.usage === previous.usage
        && (item.stageId ?? null) === (previous.stageId ?? null);
    });
    if (unchanged) approved.delete(candidate.id);
    else approved.set(candidate.id, items);
    onEdit({ revision: draft.revision, approved });
  };
  return <div className="min-w-0 pb-3 text-xs leading-5">
      {!stages && <p className="mt-1 text-muted-foreground">{t('workflowDependency.reviewHint')}</p>}
      {[...groups].map(([group, members]) => <section key={group} className="mt-3 min-w-0">
        <h4 className="font-medium text-muted-foreground">{t(`workflowDependency.${group}`)}</h4>
        <ul className="divide-y divide-border/40">{members.map(row => {
          const { candidate, items, approved, valid } = row;
          const editing = draft.editing === candidate.id;
          return <li key={candidate.id} data-dependency-candidate={candidate.id} className="min-w-0 space-y-1.5 py-2">
            <DependencyCaption item={candidate} />
            {candidate.status !== 'available' && candidate.status !== 'external' && <p className="break-words text-muted-foreground">{t('workflowDependency.noSource')}</p>}
            {editing ? <DispositionEditor row={row} stages={stages} disabled={disabled}
              onCancel={() => onEdit({ ...draft, editing: undefined })} onApprove={next => approve(row, next)} /> : <>
              {items.map(item => <div key={item.stageId ?? item.action} className="min-w-0 space-y-0.5 [overflow-wrap:anywhere]">
                <p>{item.purpose}</p>
                <p className="flex flex-wrap items-baseline gap-x-2 text-muted-foreground">
                  {!stages && !approved && <span>{t('forge.preview.recommendationLabel')}</span>}
                  <span>{t(`workflowDependency.action.${item.action}`)}</span>
                  {item.stageId && <><span>{t('workflowDependency.stage')}: <code>{item.stageId}</code></span><span>{t(`workflowDependency.usage.${item.usage}`)}</span></>}
                </p>
              </div>)}
              {!stages && items[0]?.action === 'internalize' && <p>{t('workflowDependency.internalizeHint')}</p>}
              {!executableKinds.has(candidate.kind) && items.some(item => item.usage === 'required') &&
                <p className="text-muted-foreground">{t(items[0].action === 'retain' ? 'workflowDependency.deliveryOnly' : 'errors.workflow-dependency.unsupported')}</p>}
              <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                {approved ? <span className="text-muted-foreground">{t('workflowDependency.approved')}</span> : valid &&
                  <Button type="button" size="sm" variant="outline" className={smallButton} data-dependency-approve
                    disabled={disabled || !!draft.editing} onClick={() => approve(row, items)}>{t('workflowDependency.approve')}</Button>}
                <Button type="button" size="sm" variant="ghost" className={smallButton} data-dependency-edit
                  disabled={disabled || !!draft.editing} onClick={() => onEdit({ ...draft, editing: candidate.id })}>{t('workflowDependency.edit')}</Button>
              </div>
            </>}
          </li>;
        })}</ul>
      </section>)}
      {invalid && <p role="alert" className="text-destructive">{t('workflowDependency.limits')}</p>}
      {stages && dirty && !draft.editing && <div className="mt-2 flex flex-wrap gap-2">
        <Button type="button" size="sm" className={smallButton} data-dependency-apply disabled={disabled || !ready} onClick={onApply}>
          {saving && <Loader2 className="size-3 animate-spin" />}{t('workflowDependency.apply')}
        </Button>
        <Button type="button" size="sm" className={smallButton} variant="ghost" disabled={disabled} onClick={() => onEdit(null)}>{t('common.discard')}</Button>
      </div>}
    </div>;
}

function DispositionEditor({ row, stages, disabled, onCancel, onApprove }: {
  row: ReviewRow;
  stages?: Set<string>;
  disabled: boolean;
  onCancel: () => void;
  onApprove: (items: DependencyDecision[]) => void;
}) {
  const { t } = useTranslation();
  const { items, actions, candidate } = row;
  const [action, setAction] = useState<DependencyAction | ''>(() => actions.includes(items[0]?.action) ? items[0].action : '');
  const newEntry = () => ({ key: crypto.randomUUID(), stageId: '', purpose: '', usage: 'optional' as const });
  const [fields, setFields] = useState(() => items.length ? items.map(item => ({ key: crypto.randomUUID(),
    stageId: item.stageId ?? '', purpose: item.purpose, usage: item.usage })) : [newEntry()]);
  const update = (key: string, patch: Partial<DependencyDecision>) => setFields(current => current.map(item =>
    item.key === key ? { ...item, ...patch, stageId: patch.stageId ?? item.stageId } : item));
  const binding = !!action && bindsStage(action);
  const visible = binding ? fields : fields.slice(0, 1);
  // A generated stage can keep an existing internalization verbatim, but cannot send new content.
  const frozen = !!stages && action === 'internalize';
  const decisions: DependencyDecision[] = frozen ? row.suggestion : !action ? [] : visible.map(field => ({ candidateId: candidate.id,
    action, purpose: field.purpose.trim(), usage: binding ? field.usage : 'optional', stageId: binding ? field.stageId : null }));
  const valid = validDisposition(decisions, actions, stages);
  return <fieldset disabled={disabled} className="min-w-0 space-y-2">
    <Select value={action} disabled={disabled} onValueChange={value => setAction(value as DependencyAction)}>
      <SelectTrigger size="sm" className="w-full min-w-0" aria-label={t('workflowDependency.method')}><SelectValue placeholder={t('workflowDependency.method')} /></SelectTrigger>
      <SelectContent>{actions.map(choice => <SelectItem key={choice} value={choice}>{t(`workflowDependency.action.${choice}`)}</SelectItem>)}</SelectContent>
    </Select>
    {action === 'internalize' && !stages && <p>{t('workflowDependency.internalizeHint')}</p>}
    {visible.map(item => <div key={item.key} className="min-w-0 space-y-1.5">
      {binding && (stages ? <Select value={item.stageId} disabled={disabled} onValueChange={stageId => update(item.key, { stageId })}>
        <SelectTrigger size="sm" className="w-full min-w-0" aria-label={t('workflowDependency.stage')}><SelectValue placeholder={t('workflowDependency.stage')} /></SelectTrigger>
        <SelectContent>{[...stages].map(id => <SelectItem key={id} value={id} disabled={fields.some(other => other.key !== item.key && other.stageId === id)}>{id}</SelectItem>)}</SelectContent>
      </Select> : <>
        <Input aria-label={t('workflowDependency.stage')} placeholder={t('workflowDependency.stage')} value={item.stageId}
          onChange={event => update(item.key, { stageId: event.target.value })} />
        {!STAGE_ID.test(item.stageId) && <p className="text-muted-foreground">{t('workflowDependency.stageHint')}</p>}
      </>)}
      <Input data-dependency-purpose aria-label={t('workflowDependency.purpose')} placeholder={t('workflowDependency.purpose')}
        value={frozen ? row.suggestion[0].purpose : item.purpose} readOnly={frozen} maxLength={PURPOSE_LIMIT}
        onChange={event => update(item.key, { purpose: event.target.value })} />
      {binding && <div className="flex flex-wrap items-center gap-1.5">
        <DependencyUsageField value={item.usage} onChange={usage => update(item.key, { usage })} />
        {fields.length > 1 && <Button type="button" size="sm" variant="ghost" className={smallButton}
          onClick={() => setFields(fields.filter(other => other.key !== item.key))}>{t('common.remove')}</Button>}
      </div>}
    </div>)}
    {binding && new Set(fields.map(item => item.stageId)).size !== fields.length && <p role="alert" className="text-destructive">{t('workflowDependency.limits')}</p>}
    <div className="flex flex-wrap gap-1.5">
      {binding && fields.length < (stages?.size ?? MAX_PLANNED_STAGES) && <Button type="button" size="sm" variant="outline" className={smallButton} disabled={!valid}
        onClick={() => setFields([...fields, newEntry()])}>{t('workflowDependency.addStage')}</Button>}
      <Button type="button" size="sm" className={smallButton} data-dependency-approve disabled={!valid || disabled}
        onClick={() => onApprove(decisions)}>{t('workflowDependency.approve')}</Button>
      <Button type="button" size="sm" className={smallButton} variant="ghost" onClick={onCancel}>{t('common.cancel')}</Button>
    </div>
  </fieldset>;
}
