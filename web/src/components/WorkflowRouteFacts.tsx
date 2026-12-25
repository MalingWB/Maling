import { useTranslation } from 'react-i18next';
import { displayStatus } from '@/i18n';
import type { WorkflowDsl, WorkflowEdgeDsl } from '@/types';

/** Details for one declared edge, shared by the definition graph and the editor. */
export function WorkflowRouteFacts({ workflow, edge }: { workflow: WorkflowDsl; edge: WorkflowEdgeDsl }) {
  const { t } = useTranslation();
  const source = workflow.nodes.find(n => n.id === edge.from);
  const target = workflow.nodes.find(n => n.id === edge.to);
  const condition = source?.type === 'worker' ? source.success_condition : null;
  const newRound = edge.to === '$new-round';
  const destination = newRound ? `${t('status.new-round')} → ${edge.new_round_entry === '$entry' ? workflow.entry : edge.new_round_entry ?? '—'}`
    : edge.to === '$end' ? t('workflowEditor.nodeLabels.end')
    : target?.type === 'parallel-group' ? t('forge.preview.groupTarget', { group: target.id, steps: target.branches.map(b => b.stages.join(' → ')).join(' / ') })
    : edge.on === 'failure' && edge.to === edge.from ? t('forge.preview.retryOnly', { stage: edge.from }) : edge.to;
  return <div data-workflow-route-detail className="min-w-0 space-y-1 break-all text-sm">
    <p>{edge.from} · {displayStatus(t, edge.on)} → {destination}</p>
    {condition ? <p>{t('forge.preview.successCondition')} · <code>{typeof condition === 'object' && 'expression' in condition ? condition.expression : JSON.stringify(condition)}</code></p>
      : source && <p>{t(source.type === 'worker' && source.manual_check ? 'workflowEditor.manualCheck'
        : source.type === 'parallel-group' ? 'workflowEditor.routeGroupResult' : 'workflowEditor.routeExecutionResult')}</p>}
    {edge.on === 'failure' && (newRound || target) && <p>{t(newRound ? 'workflow.maxRounds' : 'workflow.maxAttempts')} · {(newRound ? workflow.control?.max_rounds : workflow.control?.max_attempts) ?? t('workflow.unlimited')}</p>}
  </div>;
}
