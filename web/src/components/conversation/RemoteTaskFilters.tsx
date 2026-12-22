import { useCallback, useEffect, useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2, Search } from 'lucide-react';
import { getRemoteTaskOptions } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import type { RemoteTaskOptionsPageVm } from '@/types';
import { checkBoardScope, useTaskRead, type AccessLost, type BoardScope } from './remoteTaskReads';

// The server returns projects in full without pagination; 500 is a client-side defensive cap.
const PROJECT_OPTION_LIMIT = 500;
const OPTION_PAGE_SIZE = 50;
const SEARCH_DELAY_MS = 300;

type OptionPage = RemoteTaskOptionsPageVm & { clipped: boolean };
interface OptionProps {
  scope: BoardScope;
  registrationId?: string;
  projectId?: string | null;
  value: string | null | undefined;
  onChange: (id: string | null | undefined) => void;
  onAccessLost: AccessLost;
}

// An omitted project requests projects; a null project disables the plan picker.
// Values are tagged so server IDs cannot collide with navigation or null/all.
export function RemoteTaskOptions({ scope, registrationId, projectId, value, onChange, onAccessLost }: OptionProps) {
  const { t } = useTranslation();
  const plan = projectId !== undefined;
  const label = t(plan ? 'remote.board.plan' : 'remote.board.project');
  const all = t(plan ? 'remote.board.allPlans' : 'remote.board.allProjects');
  const { state, load } = useTaskRead<OptionPage>(onAccessLost);
  const options = state?.value;
  const matches = !registrationId || !options || registrationId === options.registrationId;
  const page = matches ? options : undefined;
  const read = useCallback((previous?: OptionPage) => load('options', async () => {
    const cursor = plan ? previous?.nextCursor ?? null : null;
    const result = await getRemoteTaskOptions({ ...scope, projectId: projectId ?? null, cursor,
      ...(plan && previous ? { registrationId: previous.registrationId } : {}) });
    checkBoardScope(scope, result);
    if (!result.registrationId || (plan && previous && result.registrationId !== previous.registrationId)) {
      throw { code: 'multica.runtime-offline' };
    }
    if (result.projectId !== (projectId ?? null)) throw new Error('Invalid option page');
    if (!plan) {
      if (result.nextCursor !== null || result.items.length > PROJECT_OPTION_LIMIT) {
        throw new Error('Invalid option page');
      }
      return { ...result, items: result.items, clipped: false };
    }
    if (result.items.length > OPTION_PAGE_SIZE || (cursor !== null && result.nextCursor === cursor)) {
      throw new Error('Invalid option page');
    }
    const items = new Map(previous?.items.map(item => [item.id, item]));
    for (const item of result.items) items.set(item.id, item);
    const retained = [...items.values()].slice(-OPTION_PAGE_SIZE * 2);
    const selected = value && items.get(value);
    if (selected && !retained.includes(selected)) retained.unshift(selected);
    return { ...result, items: retained, clipped: !!previous?.clipped || retained.length < items.size };
  }), [plan, projectId, scope, load, value]);
  useEffect(() => {
    if (projectId !== null && !state) void read();
  }, [read, projectId, state]);
  useEffect(() => {
    if (!matches) onAccessLost('runtime');
  }, [matches, onAccessLost]);
  const busy = projectId !== null && (!state || state.status === 'loading');
  const failed = state?.status === 'error' || state?.status === 'unavailable';
  const choice = value === undefined ? 'all' : value === null ? 'unscheduled' : `id:${value}`;
  return <div className="flex min-w-0 max-w-full flex-[1_1_8rem] flex-wrap items-center gap-1">
    <Select value={choice} disabled={projectId === null || busy || !page} onValueChange={next => {
      if (next === 'more') void read(page);
      else if (next === 'back') void read();
      else if (next === 'all') onChange(undefined);
      else if (next === 'unscheduled') onChange(null);
      else if (next.startsWith('id:')) onChange(next.slice(3));
    }}>
      <SelectTrigger size="sm" className="min-w-0 flex-1 [&_[data-slot=select-value]]:truncate"
        data-testid={plan ? 'remote-board-plan' : 'remote-board-project'} aria-label={label} aria-busy={busy}>
        {busy && <Loader2 className="animate-spin" />}<SelectValue placeholder={all} />
      </SelectTrigger>
      <SelectContent align="start" className="max-w-80 [overflow-wrap:anywhere]">
        <SelectItem value="all">{all}</SelectItem>
        {plan && page && <SelectItem value="unscheduled">{t('remote.board.unscheduled')}</SelectItem>}
        {page?.clipped && <SelectItem value="back">{t('common.back')}</SelectItem>}
        {page?.items.map(item => <SelectItem key={item.id} value={`id:${item.id}`} textValue={item.name}>{item.name}</SelectItem>)}
        {page?.nextCursor && <SelectItem value="more">{t('remote.board.moreOptions')}</SelectItem>}
      </SelectContent>
    </Select>
    {failed && <Button type="button" variant="ghost" size="sm" className="h-auto max-w-full whitespace-normal text-xs text-destructive"
      onClick={() => void read(page)}>{t('remote.board.optionsFailed')} · {t('common.retry')}</Button>}
  </div>;
}

export function TaskSearch({ onSearch }: { onSearch: (search: string) => void }) {
  const { t } = useTranslation();
  const timer = useRef<number | undefined>(undefined);
  const composing = useRef(false);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const schedule = (value: string) => {
    window.clearTimeout(timer.current);
    if (!composing.current) timer.current = window.setTimeout(() => onSearch(value.trim()), SEARCH_DELAY_MS);
  };
  return <div className="relative min-w-0 max-w-full flex-[2_1_12rem]">
    <Search className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
    <Input type="search" className="h-8 pl-8" data-testid="task-search-input" placeholder={t('remote.board.search')}
      aria-label={t('remote.board.search')} onChange={event => schedule(event.target.value)}
      onCompositionStart={() => { composing.current = true; window.clearTimeout(timer.current); }}
      onCompositionEnd={event => { composing.current = false; schedule(event.currentTarget.value); }}
      onKeyDown={event => {
        if (event.key === 'Enter' && !event.nativeEvent.isComposing) {
          window.clearTimeout(timer.current);
          onSearch(event.currentTarget.value.trim());
        }
      }} />
  </div>;
}
