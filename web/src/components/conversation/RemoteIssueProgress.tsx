import { useEffect, useRef } from 'react';
import { useStableCallbacks } from '@/hooks/use-stable-callbacks';
import { useTranslation } from 'react-i18next';
import { ChevronDown, Loader2 } from 'lucide-react';
import { getRemoteIssueProgress } from '@/api';
import { Button } from '@/components/ui/button';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import type { RemoteFlowNodeVm, RemoteIssueLocator, RemoteTaskBoardPageVm } from '@/types';
import { checkBoardScope, useTaskRead, type AccessLost, type ReadState } from './remoteTaskReads';

const STATES = ['pending', 'ready', 'dispatched', 'running', 'done', 'skipped', 'cancelled'] as const;

// A node is not a queued task. Its details never offer a claim or infer execution order.
function NodeDetails({ node }: { node: RemoteFlowNodeVm }) {
  const { t } = useTranslation();
  const state = node.held ? 'held' : node.blockedCategory ? 'blocked' : STATES.find(s => s === node.state) ?? 'unknown';
  const title = <>
    <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{node.name}</span>
    {node.round > 0 && <span className="text-xs text-muted-foreground">{t('remote.queue.round', { round: node.round })}</span>}
    {node.executor && <span className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">{node.executor}</span>}
    <span className="text-xs font-medium">{t(`remote.flow.${state}`)}</span>
  </>;
  const row = 'flex h-auto min-w-0 w-full flex-wrap items-center justify-start gap-x-3 gap-y-1 px-2 py-1.5 text-left text-sm font-normal whitespace-normal';
  if (!node.instructions && !node.reason && !node.requireOutput && !node.outputFields.length) return <li className={row}>{title}</li>;
  return <li><Collapsible>
    <CollapsibleTrigger asChild><Button variant="ghost" size="sm" className={row}>
      {title}<ChevronDown className="size-3.5 shrink-0" />
    </Button></CollapsibleTrigger>
    <CollapsibleContent className="space-y-2 px-2 pb-2 text-xs text-muted-foreground whitespace-pre-wrap [overflow-wrap:anywhere]">
      {node.reason && <p>{node.reason}</p>}
      {node.instructions && <p>{node.instructions}</p>}
      {node.requireOutput && <p>{t('remote.flow.noteRequired')}</p>}
      {node.outputFields.length > 0 && <p>{t('remote.queue.requirements')} · {node.outputFields.map(field =>
        `${field.name || field.key}${field.required ? ' *' : ''}`).join(' · ')}</p>}
    </CollapsibleContent>
  </Collapsible></li>;
}

export function RemoteIssueProgress({ locator, onAccessLost, completedRead, open, onSelect }: {
  locator: RemoteIssueLocator; onAccessLost: AccessLost; completedRead?: ReadState<RemoteTaskBoardPageVm>;
  open: boolean; onSelect: (id: string | null) => void;
}) {
  const { t } = useTranslation();
  const { state, load, invalidate } = useTaskRead<RemoteFlowNodeVm[]>(onAccessLost);
  const wasOpen = useRef(false);
  const { request } = useStableCallbacks({ request: (refresh = false) => load(locator.issueId, async () => {
    const result = await getRemoteIssueProgress(locator);
    checkBoardScope(locator, result);
    if (result.runtimeId !== locator.runtimeId || result.registrationId !== locator.registrationId) throw { code: 'multica.runtime-offline' };
    if (result.issueId !== locator.issueId) throw new Error('Unexpected issue');
    return result.nodes;
  }, refresh) });
  useEffect(() => {
    // A new board read can return identical task rows even if a future node changed.
    // Pagination and in-flight reads do not refresh the expanded issue.
    if (open && (!wasOpen.current || completedRead)) void request(wasOpen.current);
    wasOpen.current = open;
  }, [open, completedRead, request]);
  useEffect(() => {
    if (!open && (state?.status === 'ready' || state?.status === 'error')) invalidate();
  }, [open, state?.status, invalidate]);
  return <Collapsible className={open ? 'w-full min-w-0' : 'shrink-0'} open={open} onOpenChange={next => onSelect(next ? locator.issueId : null)}>
    <CollapsibleTrigger asChild>
      <Button type="button" variant="ghost" size="sm" data-testid={`remote-progress-${locator.issueId}`}
        className="h-7 px-2 text-xs text-muted-foreground">
        {t('remote.flow.title')}<ChevronDown className={open ? 'rotate-180' : ''} />
      </Button>
    </CollapsibleTrigger>
    <CollapsibleContent className="min-w-0 py-1">
      {state?.status === 'loading' && <p role="status" className="flex items-center gap-2 px-2 text-xs text-muted-foreground">
        <Loader2 className="size-3.5 animate-spin" />{t('remote.flow.loading')}
      </p>}
      {(state?.status === 'error' || state?.status === 'unavailable') && <div role="alert" className="flex items-center gap-2 px-2 text-xs">
        {t('remote.flow.unavailable')}<Button type="button" variant="outline" size="sm" onClick={() => void request()}>{t('common.retry')}</Button>
      </div>}
      {state?.status === 'ready' && state.value?.length === 0 && <p className="px-2 text-xs text-muted-foreground">{t('remote.flow.empty')}</p>}
      {(state?.status === 'ready' || state?.status === 'loading') && !!state.value?.length && <ul className="max-h-72 overflow-x-hidden overflow-y-auto border-l border-border/60 pl-2">
        {state.value.map(node => <NodeDetails key={JSON.stringify([node.id, node.round])} node={node} />)}
      </ul>}
    </CollapsibleContent>
  </Collapsible>;
}
